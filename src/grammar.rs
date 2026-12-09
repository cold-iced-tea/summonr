//! The terminal grammar. Every clause has a keyword spelling and a flag
//! spelling; both parse to the same `Op`. Nothing downstream of this module
//! knows which spelling was typed.

use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ReagentScope {
    pub reagent: String,
    pub version: Option<u32>,
    pub select: Vec<String>,
    pub all: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Op {
    pub verb: String,
    /// `--help` / `-h` after the command: show its help instead of running it.
    pub help: bool,
    pub positionals: Vec<String>,
    pub model: Option<String>,
    pub settings: BTreeMap<String, String>,
    pub args: BTreeMap<String, String>,
    /// Inputs whose values are read from files (`reading k=PATH`), merged
    /// into `args` by the CLI before the request is sent.
    pub arg_files: BTreeMap<String, String>,
    pub name: Option<String>,
    pub task: Option<String>,
    pub wait: bool,
    pub json: bool,
    pub timeout: Option<String>,
    pub version: Option<u32>,
    pub replace: bool,
    pub check_all: bool,
    pub confirm: bool,
    /// Approval floor on a grant (`warded FLOOR` / `--hold FLOOR`).
    pub hold: Option<crate::ritual::Floor>,
    /// Whether a grant allows model-chosen targets (`targets open|closed` / `--targets open|closed`).
    pub open_targets: Option<bool>,
    /// Show the full definition diff on `allow --confirm` even when long (`diff` / `--diff`).
    pub diff: bool,
    pub unbound: bool,
    /// Snapshot petition ID for `petition permit all through ID` (`--through ID`).
    pub through: Option<String>,
    pub expected_hash: Option<String>,
    pub dry_run: bool,
    pub against: Option<String>,
    /// A public key (`ed25519:…`) for `familiar add` or `peer add`.
    pub key: Option<String>,
    /// Hardware-backed OpenSSH key path for owner presence (`presence PATH` / `--presence PATH`).
    pub presence: Option<String>,
    /// A peer core's URL for `peer add`.
    pub url: Option<String>,
    /// A CA certificate file for checking RFC 3161 timestamps with `verify`.
    pub tsa_ca: Option<String>,
    /// The pinned peer core `mcp` talks to, as the familiar named by `as`.
    pub via: Option<String>,
    pub socket: Option<String>,
    /// With `graveyard` / `history`: list this run's child summons instead.
    pub children: Option<String>,
    /// With `children`: every descendant as a tree (`recursive` / `--recursive`).
    pub recursive: bool,
    /// With `graveyard` / `history`: how many ended summons to return (1..=1000).
    pub limit: Option<u32>,
    /// With `graveyard` / `history`: only summons that ended before this summon ID.
    pub before: Option<String>,
    /// A pact a familiar may call under, for `familiar allow`.
    pub pact: Option<String>,
    /// A provider a familiar may probe.
    pub attune: Option<String>,
    /// Why, for `pact decline`, `reject` or `end`.
    pub reason: Option<String>,
    pub record: Option<String>,
    pub replay: Option<String>,
    pub strict: bool,
    /// Approve the demo's held write without an interactive prompt.
    pub yes: bool,
    pub demo_repo: Option<String>,
    pub demo_since: Option<String>,
    pub boundaries: bool,
    pub benchmark: bool,
    pub argv: Vec<String>,
    pub dataset_ritual: Option<String>,
    pub dataset_since: Option<String>,
    pub dataset_until: Option<String>,
    pub dataset_outcome: Option<String>,
    pub fingerprints_only: bool,
    pub simulate: bool,
    pub baseline: bool,
    /// An assay that performs its writes for real.
    pub live: bool,
    /// Only the outcome, result, usage and child runs (`brief` / `--brief`).
    pub brief: bool,
    /// Cancel the summon if this waiting client goes away
    /// (`tethered` / `--cancel-on-drop`).
    pub cancel_on_drop: bool,
    /// `all` outside a reagent scope selects the command’s complete list.
    pub all: bool,
    pub pending_fences: bool,
    pub scopes: Vec<ReagentScope>,
    pub on: BTreeMap<String, String>,
    pub into: BTreeMap<String, String>,
    pub file: Option<String>,
    pub schema: Option<String>,
    pub session: Option<String>,
    pub format: Option<String>,
    /// Org charter clauses.
    pub parent: Option<String>,
    pub scope: Option<String>,
    pub signing: Option<String>,
    pub custody: Option<String>,
    pub template: Option<String>,
    pub expires: Option<String>,
    pub seq: Option<u64>,
    /// `pool draws` filter clauses.
    pub pool_filter: Option<String>,
    pub cost_center: Option<String>,
    pub caller_filter: Option<String>,
    pub ritual_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    /// Index into the argument list (0 is the verb).
    pub pos: usize,
    pub token: String,
    pub msg: String,
    pub hint: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.token.is_empty() {
            write!(f, "{}", self.msg)?;
        } else if self.msg.contains(&format!("`{}`", self.token)) {
            write!(f, "{} (argument {})", self.msg, self.pos + 1)?;
        } else {
            write!(f, "`{}`: {} (argument {})", self.token, self.msg, self.pos + 1)?;
        }
        if !self.hint.is_empty() {
            if self.hint.starts_with("summonr help") {
                write!(f, "\n  run `{}`", self.hint)?;
            } else {
                write!(f, "\n  usage: {}", self.hint)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Style {
    Keyword,
    Flag,
}

/// (ritual name, plain name, takes a target, one-line meaning)
pub const VERBS: &[(&str, &str, bool, &str)] = &[
    (
        "validate",
        "compile",
        true,
        "Check a ritual file offline and return its compiled contract",
    ),
    (
        "invoke",
        "run",
        true,
        "Execute a saved ritual or a ritual file",
    ),
    (
        "rehearse",
        "",
        true,
        "Validate and preview an invocation without executing it",
    ),
    (
        "inscribe",
        "save",
        true,
        "Save a ritual file (or live session) as a new versioned ritual",
    ),
    (
        "efface",
        "unsave",
        true,
        "Remove a saved ritual, or one version of it; its runs stay in history",
    ),
    (
        "summon",
        "session",
        true,
        "Open an interactive summon session (or `list` / `close ID`)",
    ),
    (
        "soul",
        "system",
        true,
        "Set or inspect the system prompt of a live summon session",
    ),
    (
        "bind",
        "attach",
        true,
        "Attach a file or text binding to a live summon session",
    ),
    (
        "imbue",
        "configure",
        true,
        "Set model settings or mana limits on a live summon session",
    ),
    (
        "bid",
        "ask",
        true,
        "Send a bounded prompt turn to a live summon session",
    ),
    (
        "lethe",
        "forget",
        true,
        "Trim or clear conversation turns from a live summon session",
    ),
    (
        "sweep",
        "experiment",
        true,
        "Run a parameter sweep over models, settings, or cases",
    ),
    (
        "judge",
        "score",
        true,
        "Score an experiment's trials against expected outputs or a touchstone",
    ),
    (
        "weigh",
        "rank",
        true,
        "Rank variants in an experiment or compare two experiments",
    ),
    (
        "fence",
        "reconcile",
        true,
        "Review and resolve interrupted external writes",
    ),
    (
        "grimoire",
        "rituals",
        false,
        "List saved rituals; `read NAME` shows one",
    ),
    (
        "grant",
        "allow",
        true,
        "Give a ritual standing permission to use selected tools within a scope until revoked",
    ),
    ("revoke", "disallow", true, "Withdraw matching authority"),
    ("circle", "list", false, "List active summons"),
    (
        "job",
        "queue",
        false,
        "Coordinate shared work and its results",
    ),
    (
        "reliquary",
        "registry",
        false,
        "Publish and install signed ritual packs",
    ),
    (
        "rite",
        "workflow",
        false,
        "Run multi-stage rites with gates and assumptions",
    ),
    (
        "audit",
        "",
        false,
        "Inspect or verify the tamper-evident administrative audit log",
    ),
    (
        "operator",
        "",
        false,
        "Manage RBAC operator keys and roles: new, add, list, revoke",
    ),
    (
        "org",
        "",
        false,
        "Signed org tree: init, charter, admit, activate, tree, show",
    ),
    (
        "rbac",
        "",
        false,
        "Manage RBAC roles, reagent permissions, and actor bindings",
    ),
    ("await", "wait", true, "Block until a summon ends"),
    (
        "banish",
        "stop",
        true,
        "Request graceful termination of a summon",
    ),
    (
        "revive",
        "resume",
        true,
        "Resume an exhausted, cancelled, or interrupted summon from its last checkpoint",
    ),
    (
        "recast",
        "",
        true,
        "Branch from an earlier checkpoint of an ended summon: RUN STEP",
    ),
    (
        "follow",
        "tail",
        true,
        "Follow a summon's live events until it ends",
    ),
    (
        "key",
        "",
        false,
        "Manage keys: new FILE, init-root FILE, sign-grant ...",
    ),
    (
        "demo",
        "",
        false,
        "Draft release notes with a model or replay a recorded run offline",
    ),
    ("exhume", "dataset", false, "Export ended runs' model steps to a local JSONL dataset"),
    ("possess", "launch", true, "Run an agent CLI as a familiar's mapped OS user, or list / end / check possessions"),
    ("graveyard", "history", false, "List ended summons"),
    (
        "epitaph",
        "receipt",
        true,
        "A run's signed epitaph: RUN, RUN reveal PART, or export FROM TO FILE",
    ),
    (
        "chain",
        "",
        false,
        "This core's epitaph chain: show the head, or `chain mark` to print a shareable mark",
    ),
    (
        "witness",
        "",
        true,
        "Witnessing: PEER to submit this chain, accept NAME key K, list, drop NAME, tsa URL",
    ),
    (
        "presence",
        "",
        false,
        "Manage hardware-key owner presence: enroll, status, remove, reset",
    ),
    (
        "verify",
        "",
        true,
        "Check this chain, a chain mark, or an exported or revealed file",
    ),
    (
        "listen",
        "serve-signed",
        false,
        "Accept signed requests from other devices: listen ADDRESS:PORT",
    ),
    (
        "identity",
        "whoami",
        false,
        "Show this core's public key and fingerprint",
    ),
    ("elegy", "record", true, "Read one summon's complete record"),
    (
        "ledger",
        "logs",
        true,
        "Read one summon's chronological events",
    ),
    (
        "assay",
        "test",
        true,
        "Run an assay set; record a baseline or check drift",
    ),
    (
        "drill",
        "cases",
        true,
        "Run scripted drill cases with optional input overrides for every case; writes are simulated",
    ),
    ("attune", "probe", true, "Probe a model's declared provider capabilities"),
    (
        "satchel",
        "tools",
        false,
        "List available reagents and their tools",
    ),
    (
        "familiar",
        "agent",
        false,
        "Manage signing identities and their grants for rituals, pacts, and provider probes",
    ),
    (
        "peer",
        "peers",
        false,
        "Pinned remote cores: add NAME url URL key K, list, remove NAME",
    ),
    (
        "pool",
        "pools",
        false,
        "Spending pools from config.yaml: list, draws, and kill",
    ),
    (
        "pact",
        "contract",
        false,
        "Manage and call agent-to-agent contracts",
    ),
    (
        "petition",
        "approval",
        false,
        "Review held actions and requests for standing permission. Permit or deny by ID or all; emend (correct) to deny with the right answer",
    ),
    (
        "offering",
        "proposal",
        false,
        "Review proposed rituals: list, show ID (review and exact definition), accept ID, reject ID",
    ),
    (
        "glean",
        "sample",
        true,
        "Sample real runs of a ritual as unlabeled assay cases",
    ),
    (
        "mcp",
        "",
        false,
        "Serve rituals to other agents over MCP: `mcp` (stdio) or `mcp http ADDR`",
    ),
    (
        "core",
        "",
        false,
        "Run the core; `core status` checks it; `core stop` ends it; `core restart` reloads it",
    ),
    ("help", "", false, "Show this help"),
    ("version", "", false, "Print the version"),
];

/// Positional arity for every canonical verb in `VERBS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arity {
    /// At most `n` positionals; anything past `n` is refused with this explanation.
    Max(usize, &'static str),
    /// Arity depends on a subcommand or on clauses that replace positionals.
    Contextual,
    /// Positional rules are enforced by the command's own dispatcher.
    Dispatcher,
}

/// One entry per canonical verb in `VERBS`, kept in lockstep by a unit test.
/// `Arity::Max` messages omit the leading verb; `positional_limit` prepends the
/// spelling the caller actually typed.
const ARITY: &[(&str, Arity)] = &[
    ("validate", Arity::Max(1, "takes one ritual file")),
    ("invoke", Arity::Max(1, "takes one ritual name or file")),
    ("rehearse", Arity::Max(1, "takes one ritual name or file")),
    ("inscribe", Arity::Max(1, "takes one ritual file, directory, or name")),
    ("efface", Arity::Max(1, "takes one ritual name; add `version N` to remove one version")),
    ("summon", Arity::Contextual),
    ("soul", Arity::Contextual),
    ("bind", Arity::Contextual),
    (
        "imbue",
        Arity::Max(
            1,
            "takes one session ID; use `at k=v` (`--set`) or `given requests=N` (`--arg`)",
        ),
    ),
    ("bid", Arity::Contextual),
    ("lethe", Arity::Contextual),
    ("sweep", Arity::Max(1, "takes one ritual name")),
    ("judge", Arity::Max(1, "takes one experiment ID")),
    ("weigh", Arity::Max(1, "takes one experiment ID")),
    ("fence", Arity::Max(2, "takes an action and at most one target")),
    ("grimoire", Arity::Contextual),
    ("grant", Arity::Contextual),
    ("revoke", Arity::Max(1, "takes one ritual name")),
    ("circle", Arity::Max(0, "takes no positional arguments")),
    ("job", Arity::Dispatcher),
    ("reliquary", Arity::Dispatcher),
    ("rite", Arity::Dispatcher),
    ("audit", Arity::Dispatcher),
    ("operator", Arity::Dispatcher),
    ("org", Arity::Dispatcher),
    ("rbac", Arity::Dispatcher),
    ("await", Arity::Max(1, "takes one summon")),
    ("banish", Arity::Contextual),
    ("revive", Arity::Max(1, "takes one summon")),
    ("recast", Arity::Max(2, "takes a run ID and a step ID")),
    ("follow", Arity::Max(1, "takes one summon")),
    ("key", Arity::Dispatcher),
    ("demo", Arity::Max(0, "takes no positional arguments")),
    ("exhume", Arity::Max(1, "takes one output file")),
    ("possess", Arity::Dispatcher),
    ("graveyard", Arity::Max(0, "takes no positional arguments; use `--children RUN` to list a run's children")),
    ("epitaph", Arity::Contextual),
    ("chain", Arity::Max(1, "takes no arguments or `mark`")),
    ("witness", Arity::Dispatcher),
    ("presence", Arity::Dispatcher),
    ("verify", Arity::Max(2, "takes at most a file and a chain mark")),
    ("listen", Arity::Max(1, "takes one address")),
    ("identity", Arity::Max(0, "takes no positional arguments")),
    ("elegy", Arity::Max(1, "takes one summon")),
    ("ledger", Arity::Max(1, "takes one summon")),
    ("assay", Arity::Contextual),
    ("drill", Arity::Max(1, "takes one ritual name")),
    ("attune", Arity::Max(1, "takes one <provider>/<model>")),
    ("satchel", Arity::Max(0, "takes no positional arguments")),
    ("familiar", Arity::Dispatcher),
    ("peer", Arity::Dispatcher),
    ("pool", Arity::Contextual),
    ("pact", Arity::Dispatcher),
    ("petition", Arity::Contextual),
    ("offering", Arity::Max(2, "commands act on one ID at a time")),
    ("glean", Arity::Max(2, "takes a ritual name and an optional count")),
    ("mcp", Arity::Contextual),
    ("core", Arity::Max(1, "takes at most one action: status, stop, or restart")),
    ("help", Arity::Max(1, "takes at most one command name")),
    ("version", Arity::Max(0, "takes no positional arguments")),
];

fn typed_verb<'a>(cur: &'a Cur, verb: &'a str) -> &'a str {
    match cur.a.first().map(String::as_str) {
        Some("--help" | "-h") => "help",
        Some("--version" | "-V") => "version",
        Some("dataset") => "dataset export",
        Some(raw) => raw,
        None => verb,
    }
}

fn positional_limit(verb: &str, typed: &str, op: &Op) -> Option<(usize, String)> {
    let arity = ARITY
        .iter()
        .find(|(v, _)| *v == verb)
        .map(|(_, a)| *a)?;
    match arity {
        Arity::Max(n, why) => Some((n, format!("{typed} {why}"))),
        Arity::Dispatcher => None,
        Arity::Contextual => {
            let sub = op.positionals.first().map(String::as_str);
            match verb {
                "banish" => {
                    if op.all {
                        Some((0, format!("{typed} --all takes no summon ID; name one summon or use --all")))
                    } else {
                        Some((1, format!("{typed} takes one summon; {typed} each, or use --all")))
                    }
                }
                "grimoire" => match sub {
                    Some("read") => Some((2, format!("{typed} read takes one ritual name"))),
                    _ => Some((1, format!("{typed} takes no extra arguments; use `{typed}` or `{typed} read NAME`"))),
                },
                "grant" => match sub {
                    Some("check") if op.scopes.is_empty() && !op.confirm => {
                        Some((2, format!("{typed} check takes at most one ritual name")))
                    }
                    Some("list") if op.scopes.is_empty() && !op.confirm => {
                        Some((2, format!("{typed} list takes at most one ritual name")))
                    }
                    _ => Some((1, format!("{typed} takes one ritual name"))),
                },
                "assay" => match sub {
                    Some("compare") => Some((3, format!("{typed} compare takes two series IDs or JSON files"))),
                    _ => Some((1, format!("{typed} takes one ritual name"))),
                },
                "soul" | "bind" if op.file.is_some() || op.task.is_some() =>
                    Some((1, "supply text positionally, with `to`, or with `file`".into())),
                "bid" if op.task.is_some() =>
                    Some((1, "supply the prompt positionally or with `to`".into())),
                "lethe" if op.version.is_some() =>
                    Some((1, "supply the turn count positionally or with `version`".into())),
                "soul" => Some((2, format!("{typed} takes a session ID and optional system prompt"))),
                "bind" => Some((2, format!("{typed} takes a session ID and optional text"))),
                "bid" => Some((2, format!("{typed} takes a session ID and optional prompt"))),
                "lethe" => Some((2, format!("{typed} takes a session ID and optional turn count"))),
                "epitaph" if sub == Some("verify") =>
                    Some((2, format!("{typed} verify takes one proof file or `-` for stdin"))),
                "epitaph" => None, // The remaining forms check exact lengths in epitaph_command.
                "summon" => match sub {
                    Some("close" | "show") => Some((2, format!("{typed} close/show takes one session ID"))),
                    Some("list") => Some((1, format!("{typed} list takes no extra arguments"))),
                    _ if op.name.is_some() => Some((0, "supply a session name positionally or with `as`".into())),
                    _ => Some((1, format!("{typed} takes at most one session name"))),
                },
                "mcp" => match sub {
                    Some("http") => Some((2, format!("{typed} http takes at most one address"))),
                    _ => Some((1, format!("{typed} takes `stdio` or `http ADDRESS:PORT`"))),
                },
                "petition" => match sub {
                    Some("permit" | "deny") if op.all =>
                        Some((1, format!("{typed} takes IDs or `all`"))),
                    Some("permit" | "deny" | "emend") => None,
                    Some("request") => Some((2, format!("{typed} request takes one ritual name"))),
                    _ => Some((1, format!("{typed} list takes no extra arguments"))),
                },
                "pool" => match sub {
                    Some("draws") if op.pool_filter.is_some() =>
                        Some((1, "supply a pool name positionally or with `--pool` (`pool`), not both".into())),
                    Some("draws") => Some((2, format!("{typed} draws takes at most one pool name"))),
                    Some("kill") => Some((2, format!("{typed} kill takes one pool name"))),
                    _ => Some((1, format!("{typed} list takes no extra arguments"))),
                },
                _ => unreachable!("no positional rule for {verb}"),
            }
        }
    }
}

/// What target a targeted verb requires in position 1, when a clause keyword
/// there is an error rather than an optional omitted target.
fn required_target_kind(verb: &str) -> Option<&'static str> {
    match verb {
        "invoke" | "rehearse" | "grant" | "revoke" | "efface" | "assay" | "drill" | "glean" | "sweep" => {
            Some("a ritual name")
        }
        "validate" | "inscribe" => Some("a ritual name or file"),
        "attune" => Some("a <provider>/<model>"),
        "await" | "banish" | "revive" | "recast" | "follow" | "elegy" | "ledger" | "epitaph" => {
            Some("a summon ID")
        }
        "judge" | "weigh" => Some("an experiment ID"),
        "soul" | "bind" | "imbue" | "bid" | "lethe" => Some("a session ID"),
        // Optional-target verbs (`summon`, `fence`, `verify`, `witness`) may
        // start directly with a clause keyword (e.g. `summon through ...`).
        _ => None,
    }
}

/// A value-taking keyword in position 1 followed immediately by a non-meta
/// `--flag` (such as `invoke through --arg x=1`) cannot be a clause and is
/// unambiguously a flag-escaped target name.
fn is_flag_escaped_target(tok: &str, next: Option<&str>) -> bool {
    let is_value_kw = matches!(
        tok,
        "through"
            | "as"
            | "to"
            | "within"
            | "from"
            | "version"
            | "against"
            | "recording"
            | "replaying"
            | "key"
            | "presence"
            | "url"
            | "via"
            | "socket"
            | "children"
            | "tsa-ca"
            | "pact"
            | "because"
            | "file"
            | "schema"
            | "session"
            | "format"
    );
    is_value_kw
        && matches!(
            next,
            Some(n) if n.starts_with("--") && !matches!(n, "--json" | "--help")
        )
}

/// (keyword, flag, meaning)
pub const CLAUSES: &[(&str, &str, &str)] = &[
    ("through M", "--model M", "Model override"),
    ("through ID", "--through ID", "Snapshot petition ID for `petition permit/deny all`"),
    ("at k=v ...", "--set k=v ...", "Runtime settings"),
    ("given k=v ...", "--arg k=v ...", "Typed ritual inputs"),
    (
        "reading k=PATH ...",
        "--arg-file k=PATH ...",
        "Ritual inputs whose values are a file's text (at most 1 MiB)",
    ),
    ("as NAME", "--name NAME", "Assign a name"),
    (
        "returning json",
        "--json",
        "Respond at acceptance as a JSON envelope",
    ),
    (
        "then return [json]",
        "--wait [--json]",
        "Wait for completion",
    ),
    ("within 5m", "--timeout 5m", "Bound the wait, not the work"),
    ("from R", "--from R", "Open a reagent scope"),
    (
        "selecting a b",
        "--select a,b",
        "Select tools in the open scope",
    ),
    ("all", "--all", "Select every tool in scope or show full fence history"),
    ("pending", "--pending", "With fence list: show only fences that need attention"),
    ("on k=v", "--on k=v", "Resource scope of a permission"),
    ("on under=DIR", "--under DIR", "File or sight roots anywhere beneath DIR"),
    (
        "into k=v",
        "--into k=v",
        "Destination scope of a permission",
    ),
    (
        "version N",
        "--version N",
        "Pin the preceding target or reagent",
    ),
    (
        "replacement",
        "--replace",
        "Explicitly replace the named target",
    ),
    ("confirm", "--confirm", "Confirm suspended grants for the current ritual content"),
    ("diff", "--diff", "Show the full definition diff on grant confirmation even when long"),
    ("hash H", "--hash H", "Require the reviewed ritual hash when granting authority"),
    ("ritual NAME", "--ritual NAME", "Export runs of this ritual"),
    ("since DATE", "--since DATE", "Start of the Git history or dataset window"),
    ("until DATE", "--until DATE", "Include runs ended through this UTC date"),
    ("outcome STATE", "--outcome STATE", "Export runs with this outcome"),
    ("fingerprints-only", "--fingerprints-only", "Replace each recorded request and response with a SHA-256 digest"),
    ("yes", "--yes", "Approve the held demo write without prompting"),
    ("repo PATH", "--repo PATH", "Read history from this Git checkout"),
    ("boundaries", "--boundaries", "Run the prompt injection and budget demo"),
    ("benchmark", "--benchmark", "Run the 5-question TAT-QA arithmetic benchmark live with your model"),
    ("unbound", "--unbound", "Explicitly permit a legacy petition with no recorded target binding"),
    (
        "against SET",
        "--against SET",
        "Assay set or drill file to run",
    ),
    (
        "recording PATH",
        "--record PATH",
        "Record model and tool traffic to a cassette",
    ),
    (
        "simulating",
        "--simulate",
        "Answer writes with what they would do, changing nothing",
    ),
    (
        "brief",
        "--brief",
        "Show only outcome, result, usage and child runs (always fits one reply)",
    ),
    (
        "tethered",
        "--cancel-on-drop",
        "With run --wait: cancel the summon if this client is killed or stops waiting",
    ),
    (
        "key K",
        "--key K",
        "A public key (ed25519:…) for familiar add or peer add",
    ),
    (
        "presence PATH",
        "--presence PATH",
        "Hardware-backed OpenSSH key for owner-presence-gated acts",
    ),
    ("url U", "--url U", "A peer core's URL for peer add"),
    ("pact P", "--pact P", "With familiar allow: a pact the familiar may call under"),
    ("warded FLOOR", "--hold FLOOR", "With allow: approval floor for writes (always or never)"),
    ("targets MODE", "--targets MODE", "With allow: allow model-chosen write targets (open or closed)"),
    ("attuning PROVIDER", "--attune PROVIDER", "With familiar allow or withdraw: a provider the familiar may probe"),
    ("because TEXT", "--reason TEXT", "With pact decline, reject or end: the reason"),
    (
        "tsa-ca F",
        "--tsa-ca F",
        "With verify: check RFC 3161 timestamps against this CA certificate",
    ),
    (
        "via PEER",
        "--via PEER",
        "With mcp: reach this pinned peer core instead of this device's",
    ),
    (
        "socket PATH",
        "--socket PATH",
        "With mcp: connect to an owner's agent.sock (Linux SO_PEERCRED familiar boundary)",
    ),
    (
        "children RUN",
        "--children RUN",
        "With history: list a run's child summons, ended or not",
    ),
    (
        "recursive",
        "--recursive",
        "With history children: the whole tree of descendants, with requests and tokens",
    ),
    (
        "limit N",
        "--limit N",
        "With history or pool draws: how many rows to return, 1 to 1000",
    ),
    (
        "pool NAME",
        "--pool NAME",
        "With pool draws: only draws against this pool",
    ),
    (
        "cost-center CC",
        "--cost-center CC",
        "With pool draws: only draws with this cost center",
    ),
    (
        "caller ID",
        "--caller ID",
        "With pool draws: only draws by this caller principal",
    ),
    (
        "ritual-hash H",
        "--ritual-hash H",
        "With pool draws: only draws of this ritual content hash",
    ),
    (
        "before ID",
        "--before ID",
        "With history: only summons that ended before this one",
    ),
    (
        "baseline",
        "--baseline",
        "Record the account as the baseline",
    ),
    (
        "live",
        "--live",
        "Let an assay perform its writes instead of simulating them",
    ),
    (
        "replaying PATH",
        "--replay PATH",
        "Replay a cassette offline instead of calling models and tools",
    ),
    (
        "strict",
        "--strict",
        "Fail a replay as drifted (exit 12) if recorded entries go unused",
    ),
    ("rehearse R", "run R --dry-run", "Preview without executing"),
    ("file PATH", "--file PATH", "Input file for bind, soul, or inscribe"),
    ("schema JSON", "--schema JSON", "Output JSON schema for bid"),
    ("session ID", "--session ID", "Live summon session ID for inscribe"),
    ("check all", "--check-all", "Validate every saved ritual version without changing it"),
    ("format FMT", "--format FMT", "Output format (json or ndjson) for audit export"),
    ("to TASK", "--task TASK", "Prompt or task text for an interactive bid"),
    ("parent P", "--parent P", "With org charter: parent principal name or `root`"),
    ("scope FILE", "--scope FILE", "With org charter: JSON/YAML scope file"),
    ("signing KEYFILE", "--signing KEYFILE", "With org charter: parent or root private key file"),
    ("custody C", "--custody C", "With org charter: key custody (device, token, hosted)"),
    ("template T", "--template T", "With org charter: role template (admin, reviewer, auditor, member)"),
    ("expires DUR", "--expires DUR", "With org charter: charter lifetime duration (e.g. 30d)"),
    ("seq N", "--seq N", "With org charter: charter sequence number (default 1)"),
];

const KEYWORDS: &[&str] = &[
    "through",
    "at",
    "given",
    "as",
    "to",
    "returning",
    "then",
    "within",
    "from",
    "selecting",
    "all",
    "on",
    "into",
    "reading",
    "version",
    "replacement",
    "against",
    "recording",
    "replaying",
    "simulating",
    "baseline",
    "live",
    "brief",
    "tethered",
    "key",
    "presence",
    "url",
    "via",
    "socket",
    "children",
    "recursive",
    "tsa-ca",
    "pact",
    "attuning",
    "because",
    "file",
    "schema",
    "session",
    "format",
];

pub fn canonical_verb(word: &str) -> Option<&'static str> {
    VERBS
        .iter()
        .find(|(r, p, _, _)| *r == word || (!p.is_empty() && *p == word))
        .map(|(r, _, _, _)| *r)
}

const SUBCOMMAND_SUGGESTIONS: &[(&str, &str)] = &[
    ("status", "summonr core status"),
    ("restart", "summonr core restart"),
    ("ps", "summonr circle"),
    ("summons", "summonr circle"),
    ("running", "summonr circle"),
    ("active", "summonr circle"),
    ("describe", "summonr grimoire read NAME"),
    ("read", "summonr grimoire read NAME"),
    ("export", "summonr dataset export FILE"),
    ("mark", "summonr chain mark"),
    ("accept", "summonr offering accept ID"),
    ("reject", "summonr offering reject ID"),
    ("enroll", "summonr presence enroll"),
    ("charter", "summonr org charter"),
    ("admit", "summonr org admit"),
    ("activate", "summonr org activate"),
    ("tree", "summonr org tree"),
];

/// Suggest the nearest real command (including two-word forms) for an unknown
/// first argument, using the shared `did_you_mean` matcher.
pub fn suggest_command(input: &str) -> Option<String> {
    let lower = input.to_ascii_lowercase();
    if let Some((_, cmd)) = SUBCOMMAND_SUGGESTIONS.iter().find(|(k, _)| *k == lower) {
        return Some((*cmd).to_string());
    }
    let verb_candidates = VERBS.iter().flat_map(|(r, p, _, _)| {
        std::iter::once(*r).chain((!p.is_empty()).then_some(*p))
    });
    if let Some(verb) = crate::util::did_you_mean(&lower, verb_candidates) {
        return Some(format!("summonr {verb}"));
    }
    let sub_candidates = SUBCOMMAND_SUGGESTIONS.iter().map(|(k, _)| *k);
    if let Some(sub) = crate::util::did_you_mean(&lower, sub_candidates) {
        if let Some((_, cmd)) = SUBCOMMAND_SUGGESTIONS.iter().find(|(k, _)| *k == sub) {
            return Some((*cmd).to_string());
        }
    }
    None
}

const FLAGS: &[&str] = &[
    "help",
    "model",
    "set",
    "arg",
    "arg-file",
    "name",
    "task",
    "json",
    "wait",
    "timeout",
    "from",
    "select",
    "all",
    "on",
    "under",
    "into",
    "version",
    "replace",
    "dry-run",
    "against",
    "record",
    "replay",
    "simulate",
    "baseline",
    "live",
    "brief",
    "cancel-on-drop",
    "key",
    "presence",
    "url",
    "via",
    "socket",
    "children",
    "recursive",
    "tsa-ca",
    "pact",
    "attune",
    "reason",
    "file",
    "schema",
    "session",
    "format",
];

fn scoped_clauses_for(verb: &str, sub: Option<&str>) -> &'static [&'static str] {
    match verb {
        "grant" => &["confirm", "hash", "diff", "hold", "warded", "targets"],
        "inscribe" => &["check-all"],
        "fence" => &["pending"],
        "graveyard" => &["limit", "before"],
        "invoke" | "rehearse" => &["strict"],
        "petition" => {
            if sub == Some("permit") {
                &["through", "unbound"]
            } else {
                &["through"]
            }
        }
        "demo" => &["yes", "repo", "since", "boundaries", "benchmark"],
        "exhume" => &["ritual", "since", "until", "outcome", "fingerprints-only"],
        "pool" if sub == Some("draws") => POOL_DRAWS_KEYWORDS,
        "org" if sub == Some("charter") => ORG_CHARTER_KEYWORDS,
        _ => &[],
    }
}

fn suggest_flag(verb: &str, sub: Option<&str>, name: &str) -> Option<&'static str> {
    let candidates = scoped_clauses_for(verb, sub)
        .iter()
        .copied()
        .chain(FLAGS.iter().copied());
    crate::util::did_you_mean(name, candidates)
}

fn suggest_keyword(verb: &str, sub: Option<&str>, name: &str) -> Option<&'static str> {
    let candidates = scoped_clauses_for(verb, sub)
        .iter()
        .copied()
        .chain(KEYWORDS.iter().copied());
    crate::util::did_you_mean(name, candidates)
}

fn plain_verb(canonical: &str) -> &str {
    VERBS
        .iter()
        .find(|(r, p, _, _)| *r == canonical && !p.is_empty())
        .map(|(_, p, _, _)| *p)
        .unwrap_or(canonical)
}

fn takes_target(canonical: &str) -> bool {
    VERBS.iter().any(|(r, _, t, _)| *r == canonical && *t)
}

const ORG_CHARTER_KEYWORDS: &[&str] = &[
    "parent", "scope", "signing", "custody", "template", "expires", "seq",
];

const POOL_DRAWS_KEYWORDS: &[&str] = &[
    "pool", "cost-center", "caller", "ritual-hash", "limit",
];

struct Cur<'a> {
    a: &'a [String],
    i: usize,
    verb: &'static str,
    clauses: BTreeMap<&'a str, usize>,
}

impl<'a> Cur<'a> {
    fn subcommand(&self) -> Option<&str> {
        self.a.get(1).map(String::as_str)
    }

    fn allows_scoped_clause(&self, tok: &str) -> bool {
        match self.verb {
            "grant" => matches!(tok, "confirm" | "hash" | "diff" | "warded" | "targets"),
            "fence" => tok == "pending",
            "graveyard" => matches!(tok, "limit" | "before"),
            "invoke" | "rehearse" => tok == "strict",
            "petition" => self.subcommand() == Some("permit") && tok == "unbound",
            "demo" => matches!(tok, "yes" | "repo" | "since" | "boundaries" | "benchmark"),
            "exhume" => matches!(tok, "ritual" | "since" | "until" | "outcome" | "fingerprints-only"),
            "pool" => self.subcommand() == Some("draws") && POOL_DRAWS_KEYWORDS.contains(&tok),
            "org" => self.subcommand() == Some("charter") && ORG_CHARTER_KEYWORDS.contains(&tok),
            _ => false,
        }
    }

    fn is_ritual_check(&self, tok: &str, pos: usize) -> bool {
        self.verb == "inscribe" && tok == "check" && self.a.get(pos + 1).is_some_and(|next| next == "all")
    }

    fn is_keyword(&self, tok: &str, pos: usize) -> bool {
        if KEYWORDS.contains(&tok) || self.is_ritual_check(tok, pos) {
            return true;
        }
        // A bare word fills the required ritual name before it can be a
        // command-local clause. The optional name in `allow check` also
        // takes precedence. Use `allow check --confirm` for a ritual named check.
        let name_operand = match self.verb {
            "grant" => pos == 1 || (pos == 2 && matches!(self.subcommand(), Some("check" | "list"))),
            "invoke" | "rehearse" => pos == 1,
            _ => false,
        };
        !name_operand && self.allows_scoped_clause(tok)
    }

    fn is_clause_start(&self, tok: &str, pos: usize) -> bool {
        tok.starts_with("--") || self.is_keyword(tok, pos)
    }

    fn peek(&self) -> Option<&'a str> {
        self.a.get(self.i).map(std::string::String::as_str)
    }
    fn next(&mut self) -> Option<&'a str> {
        let t = self.peek();
        if t.is_some() {
            self.i += 1;
        }
        t
    }
    fn err(&self, pos: usize, msg: impl Into<String>, hint: impl Into<String>) -> ParseError {
        ParseError {
            pos,
            token: self.a.get(pos).cloned().unwrap_or_default(),
            msg: msg.into(),
            hint: hint.into(),
        }
    }

    fn clause_index(&self, name: &str) -> usize {
        self.clauses.get(name).copied().unwrap_or(self.i.saturating_sub(1))
    }
}

fn set_once<T>(
    slot: &mut Option<T>,
    v: T,
    cur: &Cur,
    pos: usize,
    what: &str,
) -> Result<(), ParseError> {
    if slot.is_some() {
        return Err(cur.err(
            pos,
            format!("{what} is given more than once; the last value is never silently chosen"),
            "",
        ));
    }
    *slot = Some(v);
    Ok(())
}

fn split_assignment(tok: &str, cur: &Cur, pos: usize) -> Result<(String, String), ParseError> {
    match tok.split_once('=') {
        Some((k, v)) if !k.is_empty() => Ok((k.to_string(), v.to_string())),
        _ => Err(cur.err(pos, "write assignments as `name=value`", "name=value")),
    }
}

/// One or more `k=v` tokens. A flag may carry a single attached assignment.
fn assignments(
    cur: &mut Cur,
    clause_pos: usize,
    attached: Option<&str>,
    into: &mut BTreeMap<String, String>,
    hint: &str,
) -> Result<(), ParseError> {
    let mut found = Vec::new();
    if let Some(a) = attached {
        found.push((clause_pos, split_assignment(a, cur, clause_pos)?));
    } else {
        while let Some(t) = cur.peek() {
            if t.starts_with("--") || !t.contains('=') {
                break;
            }
            let pos = cur.i;
            cur.next();
            found.push((pos, split_assignment(t, cur, pos)?));
        }
    }
    if found.is_empty() {
        return Err(cur.err(clause_pos, "give at least one `name=value` assignment", hint));
    }
    for (pos, (k, v)) in found {
        if into.insert(k.clone(), v).is_some() {
            return Err(cur.err(pos, format!("`{k}` is assigned more than once"), ""));
        }
    }
    Ok(())
}

/// A single value. In a value position the token is consumed even when it is
/// spelled like a keyword; a flag value beginning with `-` needs `--flag=value`.
fn value(
    cur: &mut Cur,
    clause_pos: usize,
    attached: Option<&str>,
    is_flag: bool,
    hint: &str,
) -> Result<String, ParseError> {
    if let Some(a) = attached {
        return Ok(a.to_string());
    }
    match cur.peek() {
        Some(t) if is_flag && t.starts_with('-') && t.len() > 1 => Err(cur.err(
            cur.i,
            "a value starting with `-` must be attached with `=`",
            format!("{}=VALUE", cur.a[clause_pos]),
        )),
        Some(t) => {
            cur.next();
            Ok(t.to_string())
        }
        None => Err(cur.err(clause_pos, "give a value after this clause", hint)),
    }
}

fn number(s: &str, cur: &Cur, pos: usize) -> Result<u32, ParseError> {
    s.parse()
        .map_err(|_| cur.err(pos, format!("`{s}` isn't a version number; give a positive integer"), "version 3"))
}

pub fn parse(args: &[String]) -> Result<Op, ParseError> {
    parse_command(args, false)
}

/// The executable also enforces per-command clause restrictions.
pub fn parse_cli(args: &[String]) -> Result<Op, ParseError> {
    parse_command(args, true)
}

fn parse_command(args: &[String], executable: bool) -> Result<Op, ParseError> {
    let mut cur = Cur { a: args, i: 0, verb: "", clauses: BTreeMap::new() };
    let mut op = Op::default();
    let Some(first) = cur.next() else {
        return Err(cur.err(0, "no command given; run `summonr help` to list commands", "summonr help"));
    };
    let verb = match first {
        "--help" | "-h" => "help",
        "--version" | "-V" => "version",
        other => canonical_verb(other).ok_or_else(|| match suggest_command(other) {
            Some(cmd) => cur.err(
                0,
                format!("unknown command `{other}`; did you mean `{cmd}`?"),
                cmd,
            ),
            None => cur.err(
                0,
                format!("unknown command `{other}`; run `summonr help` to list commands"),
                "summonr help",
            ),
        })?,
    };
    cur.verb = verb;
    op.verb = verb.to_string();
    let dashdash = if verb == "possess" {
        args[1..].iter().position(|a| a == "--").map(|i| 1 + i)
    } else {
        None
    };
    let help_limit = dashdash.unwrap_or(args.len());
    // `CMD --help` / `-h` shows that command's help. Tokens before the first
    // `--help` / `-h` stay lenient so an invalid flag earlier on the line does
    // not hide help; everything after it is validated by the normal clause
    // parser so unknown flags, repeated clauses, and stray words fail (exit 2).
    if let Some(rel) = args[1..help_limit].iter().position(|a| a == "--help" || a == "-h") {
        return parse_help_invocation(args, 1 + rel, &mut cur, op, executable);
    }
    if first == "dataset" && cur.next() != Some("export") {
        return Err(cur.err(1, "`dataset` only supports `export`; run `summonr dataset export FILE`", "dataset export FILE"));
    }
    if let Some(dd) = dashdash {
        op.argv = args[dd + 1..].to_vec();
        cur.a = &args[..dd];
    }
    let positional_start = cur.i;
    if verb == "rehearse" {
        op.verb = "invoke".into();
        op.dry_run = true;
    }

    if verb == "help" && cur.peek().and_then(canonical_verb).is_some() {
        op.positionals.extend(cur.next().map(str::to_owned));
    } else if takes_target(verb) {
        if let Some(t) = cur.peek() {
            if !t.starts_with("--") {
                if verb == "banish" && t == "all" {
                    // `banish all` is the keyword spelling of `stop --all`;
                    // let the clause loop parse `all` and reject stray words.
                } else if cur.is_ritual_check(t, cur.i) {
                    // Leave the two-word check-all clause for the clause parser.
                } else if cur.is_keyword(t, cur.i) {
                    if let Some(what) = required_target_kind(verb) {
                        let next = cur.a.get(cur.i + 1).map(String::as_str);
                        if is_flag_escaped_target(t, next) {
                            cur.next();
                            op.positionals.push(t.to_string());
                        } else {
                            return Err(cur.err(
                                cur.i,
                                format!("give {what} before the clause `{t}`"),
                                format!("{first} NAME"),
                            ));
                        }
                    }
                    // Optional-target verbs (`summon`, `fence`, `verify`, ...)
                    // leave a leading clause keyword for the clause loop.
                } else {
                    cur.next();
                    op.positionals.push(t.to_string());
                }
            }
        }
    }
    while let Some(t) = cur.peek() {
        if cur.is_clause_start(t, cur.i) || t == "-h" {
            break;
        }
        cur.next();
        op.positionals.push(t.to_string());
    }

    let mut returning_seen = false;
    parse_clauses(&mut cur, &mut op, &mut returning_seen)?;

    let last = args.len().saturating_sub(1);
    check_response_timing(&cur, &op, returning_seen)?;
    if executable {
        check_command_clauses(&cur, &op)?;
    }
    // `petition emend` is spelled `correct` on the plain surface.
    if verb == "petition" && op.positionals.first().is_some_and(|s| s == "correct") {
        op.positionals[0] = "emend".into();
    }
    validate_command_constraints(&cur, &op, verb, dashdash, positional_start, last, args.len())?;
    Ok(op)
}

fn parse_help_invocation(
    args: &[String],
    help_pos: usize,
    cur: &mut Cur,
    mut op: Op,
    executable: bool,
) -> Result<Op, ParseError> {
    op.help = true;
    let before = &args[1..help_pos];
    op.positionals = before
        .iter()
        .enumerate()
        .take_while(|(i, t)| !cur.is_clause_start(t, i + 1) && *t != "-h")
        .map(|(_, token)| token.clone())
        .collect();
    let mut returning_seen = false;
    if before.iter().any(|a| a == "--json") {
        op.json = true;
    }
    if before.windows(2).any(|w| w[0] == "returning" && w[1] == "json") {
        op.json = true;
        returning_seen = true;
    }
    if before.windows(3).any(|w| w[0] == "then" && w[1] == "return" && w[2] == "json") {
        op.json = true;
    }
    cur.i = help_pos + 1;
    parse_clauses(cur, &mut op, &mut returning_seen)?;
    check_response_timing(cur, &op, returning_seen)?;
    if executable {
        check_command_clauses(cur, &op)?;
    }
    Ok(op)
}

#[allow(clippy::too_many_arguments)]
fn validate_command_constraints(
    cur: &Cur,
    op: &Op,
    verb: &str,
    dashdash: Option<usize>,
    positional_start: usize,
    last: usize,
    args_len: usize,
) -> Result<(), ParseError> {
    let typed = typed_verb(cur, verb);
    if verb == "possess" {
        let sub = op.positionals.first().map(String::as_str);
        match sub {
            Some("list") => {
                if op.positionals.len() > 1 || dashdash.is_some() {
                    return Err(cur.err(
                        last,
                        format!("`{typed} list` takes no extra arguments"),
                        format!("summonr {typed} list [--json]"),
                    ));
                }
            }
            Some("end") => {
                if op.positionals.len() != 2 || dashdash.is_some() {
                    return Err(cur.err(
                        last,
                        format!("`{typed} end` requires one possession ID"),
                        format!("summonr {typed} end po-..."),
                    ));
                }
            }
            Some("check") => {
                if op.positionals.len() > 2 || dashdash.is_some() {
                    return Err(cur.err(
                        last,
                        format!("`{typed} check` takes at most one familiar name"),
                        format!("summonr {typed} check [NAME] [--json]"),
                    ));
                }
            }
            Some(_) => {
                if op.positionals.len() != 1 || dashdash.is_none() || op.argv.is_empty() {
                    return Err(cur.err(
                        last,
                        "add `-- CMD [ARGS...]` after the familiar name",
                        "summonr launch NAME -- CMD",
                    ));
                }
            }
            None => {
                return Err(cur.err(
                    0,
                    "give a familiar name (`-- CMD`), `list`, `end ID`, or `check [NAME]`",
                    "summonr launch NAME -- CMD",
                ));
            }
        }
    }
    if op.timeout.is_some() && !op.wait && op.verb != "await" {
        return Err(cur.err(
            cur.clause_index("within"),
            "a wait timeout needs a waiting command; add `--wait` or `then return`",
            "then return json within 5m",
        ));
    }
    for s in &op.scopes {
        if s.all && !s.select.is_empty() {
            return Err(cur.err(
                last,
                format!("reagent `{}` cannot have both `all` and a tool selection; choose one", s.reagent),
                "",
            ));
        }
    }
    if op.pact.is_some() && op.verb != "familiar" {
        return Err(cur.err(cur.clause_index("pact"), "`pact` names a pact only in `familiar allow`", "familiar allow codex pact order-parts"));
    }
    if verb == "grant" && op.positionals.first().is_some_and(|s| s == "list")
        && op.scopes.is_empty() && !op.confirm
        && *op != (Op { verb: op.verb.clone(), positionals: op.positionals.clone(), json: op.json, ..Op::default() })
    {
        return Err(cur.err(last, "allow list takes only an optional ritual name and JSON output", "allow list [RITUAL] [--json]"));
    }
    if op.confirm && (verb != "grant" || *op != (Op {
        verb: op.verb.clone(),
        positionals: op.positionals.clone(),
        json: op.json,
        confirm: true,
        hold: op.hold,
        open_targets: op.open_targets,
        diff: op.diff,
        expected_hash: op.expected_hash.clone(),
        presence: op.presence.clone(),
        scopes: op.scopes.clone(),
        on: op.on.clone(),
        into: op.into.clone(),
        ..Op::default()
    })) {
        return Err(cur.err(
            cur.clause_index("confirm"),
            "confirm takes the ritual name, optional grant scopes, optional hash, diff, and JSON output",
            "allow RITUAL --confirm [--hash H] [--diff]",
        ));
    }
    if op.diff && (verb != "grant" || !op.confirm) {
        return Err(cur.err(
            cur.clause_index("diff"),
            "diff is valid only with allow --confirm",
            "allow RITUAL --confirm --diff",
        ));
    }
    if op.expected_hash.is_some()
        && (verb != "grant" || (!op.confirm && op.scopes.is_empty()))
    {
        return Err(cur.err(cur.clause_index("hash"), "hash requires an allow scope or confirm", ""));
    }
    if op.hold.is_some() && verb != "grant" {
        return Err(cur.err(cur.clause_index("warded"), "hold is valid only with allow", "allow RITUAL --from file --select write_text --hold always"));
    }
    if op.open_targets.is_some() && verb != "grant" {
        return Err(cur.err(cur.clause_index("targets"), "targets is valid only with allow", "allow RITUAL --from file --select write_text --targets open"));
    }
    if op.unbound && !(verb == "petition" && op.positionals.first().is_some_and(|s| s == "permit")) {
        return Err(cur.err(cur.clause_index("unbound"), "unbound is valid only with petition permit", ""));
    }
    if op.attune.is_some() && (op.verb != "familiar" || !matches!(
        op.positionals.first().map(String::as_str), Some("allow" | "disallow" | "withdraw")
    )) {
        return Err(cur.err(cur.clause_index("attuning"), "`attuning` belongs to `familiar allow` or `familiar withdraw`", "familiar allow codex attuning loom"));
    }
    if op.reason.is_some() && !matches!(op.verb.as_str(), "pact" | "reliquary" | "rite") {
        return Err(cur.err(cur.clause_index("because"), "`because` gives a reason only to pact, reliquary, or rite commands", "pact reject order-parts 3 because late"));
    }
    if op.cancel_on_drop && !op.wait {
        return Err(cur.err(cur.clause_index("tethered"), "`tethered` (`--cancel-on-drop`) ties a summon to a client that waits for it; add `then return` (`--wait`)", "run bench --wait --cancel-on-drop"));
    }
    if op.recursive && op.children.is_none() {
        return Err(cur.err(cur.clause_index("recursive"), "`recursive` lists the tree under `children RUN`", "history children s-1234 recursive"));
    }
    if op.children.is_some() && op.verb != "graveyard" {
        return Err(cur.err(cur.clause_index("children"), "`children` lists a run's child summons only with history", "history children s-1234"));
    }
    if op.children.is_some() && (op.limit.is_some() || op.before.is_some()) {
        let clause = if op.limit.is_some() { "limit" } else { "before" };
        return Err(cur.err(
            cur.clause_index(clause),
            "`limit` and `before` apply only to ended summons, not `children`",
            "history --limit 40 --before s-1234",
        ));
    }
    if let Some(k) = op.arg_files.keys().find(|k| op.args.contains_key(*k)) {
        return Err(cur.err(
            last,
            format!("`{k}` is given both on the command line and from a file"),
            "",
        ));
    }
    if verb == "petition" && op.positionals.first().is_some_and(|s| s == "emend") {
        if op.all || op.through.is_some() {
            return Err(cur.err(
                cur.clause_index("all"),
                "each correction is about one input: name the petitions to emend, not all",
                "petition emend p-1 p-2 category=dining",
            ));
        }
        let ids = op.positionals[1..].iter().take_while(|w| !w.contains('=')).count();
        let fields = &op.positionals[1 + ids..];
        if ids == 0 || fields.is_empty() {
            let sub_typed = cur.a.get(1).map(String::as_str).unwrap_or("emend");
            return Err(cur.err(
                positional_start + 1 + ids,
                format!("{typed} {sub_typed} takes petition IDs, then FIELD=VALUE corrections"),
                format!("{typed} {sub_typed} p-1 category=dining"),
            ));
        }
        if let Some(word) = fields.iter().find(|w| !w.contains('=') || w.starts_with('=')) {
            return Err(cur.err(
                positional_start + 1 + op.positionals[1..].iter().position(|w| w == word).unwrap_or(0),
                format!("unexpected word `{word}`: after the IDs, give FIELD=VALUE corrections"),
                "petition emend p-1 category=dining",
            ));
        }
    }
    if let Some((max, why)) = positional_limit(verb, typed, op) {
        if let Some(word) = op.positionals.get(max) {
            // Positionals occupy a contiguous prefix immediately after the verb.
            // Never suggest keyword clauses for commands that don't take them
            // (e.g. `summonr help org tree` must not suggest `then`).
            let takes_clauses = !matches!(
                verb,
                "help" | "version" | "core" | "identity" | "satchel" | "circle"
            );
            if takes_clauses {
                if let Some(cand) = suggest_keyword(verb, cur.subcommand(), word) {
                    return Err(cur.err(
                        positional_start + max,
                        format!("`{word}` isn't a clause of `{typed}` (did you mean `{cand}`?)"),
                        format!("summonr help {typed}"),
                    ));
                }
            }
            return Err(cur.err(positional_start + max, format!("unexpected word `{word}`: {why}"), ""));
        }
    }
    if verb == "exhume" && op.positionals.is_empty() {
        return Err(cur.err(last, "give an output file for the dataset export", "dataset export FILE"));
    }
    if (op.pool_filter.is_some()
        || op.cost_center.is_some()
        || op.caller_filter.is_some()
        || op.ritual_hash.is_some()
        || (verb == "pool" && op.limit.is_some()))
        && !(verb == "pool" && op.positionals.first().map(String::as_str) == Some("draws"))
    {
        return Err(cur.err(
            last,
            "draw filters (`pool`, `cost-center`, `caller`, `ritual-hash`, `limit`) are valid only with `pool draws`",
            "pools draws [--pool NAME] [--cost-center CC] [--caller ID] [--ritual-hash H] [--limit N]",
        ));
    }
    if verb == "org" {
        let sub = op.positionals.first().map(String::as_str);
        let is_charter = sub == Some("charter");
        if sub == Some("init") && op.key.is_none() {
            return Err(cur.err(last, "`org init` requires `key ed25519:...` (`--key`)", ""));
        }
        if op.key.is_some() && !matches!(sub, Some("init" | "charter")) {
            return Err(cur.err(cur.clause_index("key"), "key is valid only with org init or org charter", ""));
        }
        if !is_charter
            && (op.parent.is_some()
                || op.scope.is_some()
                || op.signing.is_some()
                || op.custody.is_some()
                || op.template.is_some()
                || op.expires.is_some()
                || op.seq.is_some())
        {
            return Err(cur.err(
                last,
                "org charter clauses (`parent`, `scope`, `template`, `custody`, `signing`, `expires`, `seq`) are valid only with `org charter`",
                "org charter summoner NAME key K parent P template T custody device signing KEYFILE",
            ));
        }
        if is_charter {
            if op.scope.is_some() && op.template.is_some() {
                return Err(cur.err(
                    last,
                    "`scope` and `template` cannot both be given",
                    "use either `scope FILE` or `template T`",
                ));
            }
            if op.key.is_none() {
                return Err(cur.err(last, "`org charter` requires `key ed25519:...` (`--key`)", ""));
            }
            if op.parent.is_none() {
                return Err(cur.err(last, "`org charter` requires `parent P` (`--parent`)", ""));
            }
            if op.scope.is_none() && op.template.is_none() {
                return Err(cur.err(
                    last,
                    "`org charter` requires either `scope FILE` (`--scope`) or `template T` (`--template`)",
                    "",
                ));
            }
            if op.custody.is_none() {
                return Err(cur.err(
                    last,
                    "`org charter` requires `custody device|token|hosted` (`--custody`)",
                    "",
                ));
            }
            if op.signing.is_none() {
                return Err(cur.err(
                    last,
                    "`org charter` requires `signing KEYFILE` (`--signing`)",
                    "",
                ));
            }
        }
    } else if op.parent.is_some()
        || op.scope.is_some()
        || op.signing.is_some()
        || op.custody.is_some()
        || op.template.is_some()
        || op.expires.is_some()
        || op.seq.is_some()
    {
        return Err(cur.err(
            last,
            "org charter clauses (`parent`, `scope`, `template`, `custody`, `signing`, `expires`, `seq`) are valid only with `org charter`",
            "org charter summoner NAME key K parent P template T custody device signing KEYFILE",
        ));
    }
    if verb == "attune" {
        if op.positionals.is_empty() {
            return Err(cur.err(
                usize::from(args_len > 1),
                format!("{typed} takes one <provider>/<model>"),
                "",
            ));
        }
        if *op != (Op {
            verb: op.verb.clone(),
            positionals: op.positionals.clone(),
            json: op.json,
            ..Op::default()
        }) {
            let index = cur.clauses.iter()
                .filter(|(name, _)| !matches!(**name, "json" | "returning"))
                .map(|(_, index)| *index)
                .min().unwrap_or(last);
            return Err(cur.err(index, "attune accepts only the JSON output clause", "probe PROVIDER/MODEL --json"));
        }
    }
    if op.check_all && *op != (Op {
        verb: "inscribe".into(),
        json: op.json,
        check_all: true,
        ..Op::default()
    }) {
        return Err(cur.err(cur.clause_index("check-all"),
            "check all takes only the JSON output clause",
            "inscribe --check-all [--json]"));
    }
    if op.positionals.is_empty() && !op.check_all && !(verb == "banish" && op.all) {
        if let Some(what) = required_target_kind(verb) {
            return Err(cur.err(usize::from(args_len > 1), format!("`{typed}` needs {what}"), ""));
        }
    }
    Ok(())
}

fn check_command_clauses(cur: &Cur, op: &Op) -> Result<(), ParseError> {
    let verb = op.verb.as_str();
    for (clause, allowed, message) in [
        ("recording", verb == "invoke", "recording is valid only with invoke"),
        ("replaying", verb == "invoke", "replaying is valid only with invoke"),
        ("simulating", verb == "invoke", "simulating is valid only with invoke"),
        ("tsa-ca", verb == "verify", "tsa-ca is valid only with verify"),
        ("key", matches!(verb, "familiar" | "peer" | "verify" | "witness" | "pact" | "audit" | "operator" | "reliquary" | "org" | "presence"),
            "key is valid only with familiar, peer, verify, witness, pact, audit, operator, reliquary, org, or presence"),
        ("via", verb == "mcp", "via is valid only with mcp"),
        ("socket", verb == "mcp", "socket is valid only with mcp"),
        ("url", verb == "peer", "url is valid only with peer add"),
        ("live", matches!(verb, "assay" | "witness" | "sweep"), "live is valid only with assay, witness compare, or sweep"),
        ("through-id", verb == "petition", "through is valid only with petition permit/deny all"),
    ] {
        if let Some(&index) = cur.clauses.get(clause).filter(|_| !allowed) {
            return Err(cur.err(index, message, ""));
        }
    }
    if verb == "fence" && (op.all || op.pending_fences)
        && (!matches!(op.positionals.first().map(String::as_str), None | Some("list"))
            || (op.all && op.pending_fences))
    {
        return Err(cur.err(
            cur.a.len().saturating_sub(1),
            "choose at most one filter, and only with fence list",
            "fence list [SUMMON] [--all | --pending]",
        ));
    }
    if op.record.is_some() && op.replay.is_some() {
        let index = cur.clause_index("recording").max(cur.clause_index("replaying"));
        return Err(cur.err(index, "replaying cannot be combined with recording", ""));
    }
    if op.strict && op.replay.is_none() {
        let index = cur.clause_index("strict");
        return Err(cur.err(index, "strict is valid only with replaying or --replay", ""));
    }
    if op.dry_run {
        if let Some(&index) = ["recording", "replaying", "simulating"]
            .iter().filter_map(|clause| cur.clauses.get(clause)).min()
        {
            return Err(cur.err(index, "recording, replaying and simulating cannot be combined with rehearse or --dry-run", ""));
        }
    }
    Ok(())
}

fn check_response_timing(cur: &Cur, op: &Op, returning_seen: bool) -> Result<(), ParseError> {
    if returning_seen && op.wait {
        return Err(cur.err(
            ["returning", "then", "wait"].iter()
                .filter_map(|clause| cur.clauses.get(clause))
                .copied().max().unwrap_or_else(|| cur.a.len().saturating_sub(1)),
            "`returning` and `then return` cannot both appear",
            "then return json",
        ));
    }
    Ok(())
}

fn conflicting_demo_clause(cur: &Cur, op: &Op, clause: &str) -> bool {
    cur.verb == "demo" && match clause {
        "boundaries" => op.benchmark || op.demo_repo.is_some() || op.demo_since.is_some(),
        "benchmark" => op.boundaries || op.demo_repo.is_some() || op.demo_since.is_some(),
        "repo" | "since" => op.boundaries || op.benchmark,
        _ => false,
    }
}

fn parse_clauses(
    cur: &mut Cur,
    op: &mut Op,
    returning_seen: &mut bool,
) -> Result<(), ParseError> {
    let mut scope_open = false;
    // Where a `--select VALUE` ended, and its value: a bare tool name right
    // after it means the author wrote `--select a b` for `--select a,b`.
    let mut after_select: Option<(usize, String)> = None;

    while let Some(tok) = cur.next() {
        let pos = cur.i - 1;
        let (name, attached, is_flag) = if let Some(rest) = tok.strip_prefix("--") {
            match rest.split_once('=') {
                Some((n, v)) => (n, Some(v), true),
                None => (rest, None, true),
            }
        } else {
            (tok, None, false)
        };
        // Normalize flag names onto the keyword they spell.
        let clause = if is_flag {
            match name {
                "help" | "json" | "wait" | "dry-run" | "replace" | "confirm" | "diff" | "unbound" | "simulate" | "baseline" | "live" | "brief" | "all" | "cancel-on-drop" | "recursive" | "yes" | "boundaries" | "benchmark" | "fingerprints-only" | "check-all" | "pending"
                    if attached.is_some() =>
                {
                    return Err(cur.err(
                        pos,
                        format!("flag `--{name}` does not take a value"),
                        format!("--{name}"),
                    ));
                }
                "help" => "help",
                "model" => "through",
                "through" if cur.verb == "petition" => "through-id",
                "set" => "at",
                "arg" => "given",
                "essence" => {
                    return Err(cur.err(
                        pos,
                        "use `mana:` in ritual definitions or pass session limits with `given` / `--arg`",
                        "mana: {requests: 2} or --arg requests=2",
                    ));
                }
                "arg-file" => "reading",
                "name" => "as",
                "task" => "to",
                "json" => "json",
                "wait" => "wait",
                "timeout" => "within",
                "from" => "from",
                "select" => "selecting",
                "all" => "all",
                "on" => "on",
                "under" => "under",
                "into" => "into",
                "version" => "version",
                "replace" => "replacement",
                "check-all" if cur.verb == "inscribe" => "check-all",
                "dry-run" => "dry-run",
                "against" => "against",
                "record" => "recording",
                "replay" => "replaying",
                "simulate" => "simulating",
                "baseline" => "baseline",
                "live" => "live",
                "brief" => "brief",
                "cancel-on-drop" => "tethered",
                "key" => "key",
                "presence" => "presence",
                "url" => "url",
                "via" => "via",
                "socket" => "socket",
                "children" => "children",
                "recursive" => "recursive",
                "tsa-ca" => "tsa-ca",
                "pact" => "pact",
                "attune" => "attuning",
                "reason" => "because",
                "file" => "file",
                "schema" => "schema",
                "session" => "session",
                "format" => "format",
                "hold" if cur.verb == "grant" => "warded",
                name if cur.allows_scoped_clause(name) => name,
                _ => {
                    let typed = typed_verb(cur, cur.verb);
                    let hint = format!("summonr help {typed}");
                    let msg = match suggest_flag(cur.verb, cur.subcommand(), name) {
                        Some(cand) => format!("`{tok}` isn't a clause of `{typed}` (did you mean `--{cand}`?)"),
                        None => format!("`{tok}` isn't a clause of `{typed}`; run `summonr help {typed}` to list its clauses"),
                    };
                    return Err(cur.err(pos, msg, hint));
                }
            }
        } else if tok == "-h" {
            "help"
        } else if cur.is_ritual_check(name, pos) {
            cur.next();
            "check-all"
        } else if cur.is_keyword(name, pos) {
            if name == "through" && cur.verb == "petition" {
                "through-id"
            } else {
                name
            }
        } else if let Some((_, first)) = after_select.as_ref().filter(|(end, _)| *end == pos) {
            return Err(cur.err(
                pos,
                "`--select` takes one value; name several tools with commas",
                format!("--select {first},{tok}"),
            ));
        } else {
            let typed = typed_verb(cur, cur.verb);
            let hint = format!("summonr help {typed}");
            let msg = match suggest_keyword(cur.verb, cur.subcommand(), tok) {
                Some(cand) => format!("`{tok}` isn't a clause of `{typed}` (did you mean `{cand}`?)"),
                None => format!("`{tok}` isn't a clause of `{typed}`; run `summonr help {typed}` to list its clauses"),
            };
            return Err(cur.err(pos, msg, hint));
        };
        cur.clauses.insert(clause, pos);

        if conflicting_demo_clause(cur, op, clause) {
            return Err(cur.err(pos, "--boundaries and --benchmark cannot be combined with each other or with --repo / --since", ""));
        }

        if parse_value_clause(clause, cur, pos, attached, is_flag, op)?
            || parse_flag_clause(clause, cur, pos, op, returning_seen)?
        {
            continue;
        }
        match clause {
            "at" => assignments(
                cur,
                pos,
                attached,
                &mut op.settings,
                "at temperature=0.2",
            )?,
            "given" => assignments(cur, pos, attached, &mut op.args, "given count=100")?,
            "reading" => assignments(cur, pos, attached, &mut op.arg_files, "reading gold=./gold.json")?,
            "on" => assignments(cur, pos, attached, &mut op.on, "on folder=Inbox")?,
            "into" => assignments(
                cur,
                pos,
                attached,
                &mut op.into,
                "into folder=Receipts",
            )?,
            // `--under DIR` is `--on under=DIR`: a file or sight grant for
            // any root beneath DIR.
            "under" => {
                let v = value(cur, pos, attached, is_flag, "--under /home/me/Work")?;
                if op.on.insert("under".into(), v).is_some() {
                    return Err(cur.err(pos, "name one directory with `--under`", "--under /home/me/Work"));
                }
            }
            "seq" => {
                let v = value(cur, pos, attached, is_flag, "seq 1")?;
                let n: u64 = v
                    .parse()
                    .map_err(|_| cur.err(pos, "seq must be a positive integer", "seq 1"))?;
                if n == 0 {
                    return Err(cur.err(pos, "seq must be at least 1", "seq 1"));
                }
                if op.seq.replace(n).is_some() {
                    return Err(cur.err(pos, "seq is given more than once", ""));
                }
            }
            "limit" => {
                let v = value(cur, pos, attached, is_flag, "limit 40")?;
                let n: u32 = v
                    .parse()
                    .map_err(|_| cur.err(pos, "limit must be an integer from 1 to 1000", "limit 40"))?;
                if !(1..=1000).contains(&n) {
                    return Err(cur.err(pos, "limit must be between 1 and 1000", "limit 40"));
                }
                set_once(&mut op.limit, n, cur, pos, "the limit")?;
            }
            "warded" => {
                let v = value(cur, pos, attached, is_flag, "--hold always")?;
                let floor = match v.as_str() {
                    "always" => crate::ritual::Floor::Always,
                    "never" => crate::ritual::Floor::Never,
                    _ => return Err(cur.err(pos, "hold must be `always` or `never`", "--hold always")),
                };
                set_once(&mut op.hold, floor, cur, pos, "the approval floor")?;
            }
            "targets" => {
                let v = value(cur, pos, attached, is_flag, "--targets open")?;
                let open = match v.as_str() {
                    "open" => true,
                    "closed" => false,
                    _ => return Err(cur.err(pos, "targets must be `open` or `closed`", "--targets open")),
                };
                set_once(&mut op.open_targets, open, cur, pos, "the targets policy")?;
            }
            "from" | "selecting" | "all" | "version" => {
                parse_scope_clause(
                    clause,
                    cur,
                    pos,
                    attached,
                    is_flag,
                    op,
                    &mut scope_open,
                    &mut after_select,
                )?;
            }
            _ => unreachable!("clause table and match are out of step"),
        }
    }
    Ok(())
}

fn set_flag(slot: &mut bool, cur: &Cur, pos: usize, label: &str) -> Result<(), ParseError> {
    if *slot {
        return Err(cur.err(pos, format!("{label} is given more than once"), ""));
    }
    *slot = true;
    Ok(())
}

fn parse_value_clause(
    clause: &str,
    cur: &mut Cur,
    pos: usize,
    attached: Option<&str>,
    is_flag: bool,
    op: &mut Op,
) -> Result<bool, ParseError> {
    let (slot, example, label): (&mut Option<String>, &str, &str) = match clause {
        "through" => (&mut op.model, "through ollama/model", "the model"),
        "through-id" => (&mut op.through, "through p-123", "the snapshot petition ID"),
        "as" => (&mut op.name, "as inbox-rite", "the name"),
        "to" => (&mut op.task, "to \"task text\"", "the task"),
        "key" => (&mut op.key, "key ed25519:…", "the key"),
        "presence" => (&mut op.presence, "presence ~/.ssh/id_ed25519_sk", "the presence key"),
        "tsa-ca" => (&mut op.tsa_ca, "tsa-ca ./ca.pem", "the timestamp CA file"),
        "via" => (&mut op.via, "via lab", "the peer"),
        "socket" => (&mut op.socket, "socket /run/summonr-agents/agent.sock", "the agent socket path"),
        "children" => (&mut op.children, "children s-1234", "the parent run"),
        "before" => (&mut op.before, "before s-1234", "the cursor summon"),
        "url" => (&mut op.url, "url http://host:port", "the URL"),
        "pact" => (&mut op.pact, "pact order-parts", "the pact"),
        "attuning" => (&mut op.attune, "attuning PROVIDER", "the attunement provider"),
        "because" => (&mut op.reason, "because \"the reason\"", "the reason"),
        "file" => (&mut op.file, "file ./notes.txt", "the file path"),
        "schema" => (&mut op.schema, "schema '{\"type\":\"object\"}'", "the schema"),
        "session" => (&mut op.session, "session m-1234", "the session ID"),
        "format" => (&mut op.format, "--format json", "the output format"),
        "parent" => (&mut op.parent, "parent root", "the parent"),
        "scope" => (&mut op.scope, "scope scope.json", "the scope file"),
        "signing" => (&mut op.signing, "signing root.key", "the signing key file"),
        "custody" => (&mut op.custody, "custody device", "the custody"),
        "template" => (&mut op.template, "template admin", "the template"),
        "expires" => (&mut op.expires, "expires 30d", "the expiry duration"),
        "against" => (&mut op.against, "against ./set.yaml", "the assay set"),
        "replaying" => (&mut op.replay, "replaying ./c.json", "the cassette path"),
        "recording" => (&mut op.record, "recording ./c.json", "the cassette path"),
        "within" => (&mut op.timeout, "within 5m", "the wait timeout"),
        "hash" => (&mut op.expected_hash, "hash H", "the ritual hash"),
        "repo" => (&mut op.demo_repo, "repo PATH", "the demo repository"),
        "since" => {
            let slot = if op.verb == "exhume" { &mut op.dataset_since } else { &mut op.demo_since };
            (slot, "since DATE", "the start date")
        }
        "ritual" => (&mut op.dataset_ritual, "ritual NAME / until DATE / outcome STATE", "ritual"),
        "until" => (&mut op.dataset_until, "ritual NAME / until DATE / outcome STATE", "until"),
        "outcome" => (&mut op.dataset_outcome, "ritual NAME / until DATE / outcome STATE", "outcome"),
        "pool" => (&mut op.pool_filter, "pool NAME", "the pool"),
        "cost-center" => (&mut op.cost_center, "cost-center CC", "the cost center"),
        "caller" => (&mut op.caller_filter, "caller familiar:NAME", "the caller"),
        "ritual-hash" => (&mut op.ritual_hash, "ritual-hash HASH", "the ritual hash"),
        _ => return Ok(false),
    };
    let v = value(cur, pos, attached, is_flag, example)?;
    set_once(slot, v, cur, pos, label)?;
    Ok(true)
}

fn parse_flag_clause(
    clause: &str,
    cur: &mut Cur,
    pos: usize,
    op: &mut Op,
    returning_seen: &mut bool,
) -> Result<bool, ParseError> {
    match clause {
        "help" => set_flag(&mut op.help, cur, pos, "help")?,
        "returning" => {
            set_flag(returning_seen, cur, pos, "response timing")?;
            if cur.peek() == Some("json") {
                set_flag(&mut op.json, cur, cur.i, "JSON output")?;
                cur.next();
            }
        }
        "then" => {
            if cur.peek() != Some("return") {
                return Err(cur.err(pos, "`then` must be followed by `return`", "then return json"));
            }
            cur.next();
            set_flag(&mut op.wait, cur, pos, "response timing")?;
            if cur.peek() == Some("json") {
                set_flag(&mut op.json, cur, cur.i, "JSON output")?;
                cur.next();
            }
        }
        "wait" => set_flag(&mut op.wait, cur, pos, "response timing")?,
        "json" => set_flag(&mut op.json, cur, pos, "JSON output")?,
        "dry-run" => set_flag(&mut op.dry_run, cur, pos, "dry-run")?,
        "check-all" => set_flag(&mut op.check_all, cur, pos, "check all")?,
        "replacement" => set_flag(&mut op.replace, cur, pos, "replacement")?,
        "confirm" => set_flag(&mut op.confirm, cur, pos, "confirm")?,
        "diff" => set_flag(&mut op.diff, cur, pos, "diff")?,
        "unbound" => set_flag(&mut op.unbound, cur, pos, "unbound")?,
        "fingerprints-only" => set_flag(&mut op.fingerprints_only, cur, pos, "fingerprints-only")?,
        "boundaries" => set_flag(&mut op.boundaries, cur, pos, "boundaries")?,
        "benchmark" => set_flag(&mut op.benchmark, cur, pos, "benchmark")?,
        "yes" => set_flag(&mut op.yes, cur, pos, "yes")?,
        "strict" => set_flag(&mut op.strict, cur, pos, "strict")?,
        "simulating" => set_flag(&mut op.simulate, cur, pos, "simulation")?,
        "baseline" => set_flag(&mut op.baseline, cur, pos, "baseline")?,
        "live" => set_flag(&mut op.live, cur, pos, "live mode")?,
        "brief" => set_flag(&mut op.brief, cur, pos, "brief")?,
        "recursive" => set_flag(&mut op.recursive, cur, pos, "recursive")?,
        "tethered" => set_flag(&mut op.cancel_on_drop, cur, pos, "tethered")?,
        "pending" => set_flag(&mut op.pending_fences, cur, pos, "pending")?,
        _ => return Ok(false),
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn parse_scope_clause(
    clause: &str,
    cur: &mut Cur,
    pos: usize,
    attached: Option<&str>,
    is_flag: bool,
    op: &mut Op,
    scope_open: &mut bool,
    after_select: &mut Option<(usize, String)>,
) -> Result<(), ParseError> {
    match clause {
        "from" => {
            let v = value(cur, pos, attached, is_flag, "from mail selecting read")?;
            if op.scopes.iter().any(|s| s.reagent == v) {
                return Err(cur.err(pos, format!("reagent `{v}` is scoped more than once"), ""));
            }
            op.scopes.push(ReagentScope {
                reagent: v,
                ..Default::default()
            });
            *scope_open = true;
        }
        "selecting" => {
            if !*scope_open {
                return Err(cur.err(
                    pos,
                    "open a reagent scope with `from REAGENT` (`--from`) before selecting tools",
                    "from mail selecting read",
                ));
            }
            let mut names: Vec<String> = Vec::new();
            if is_flag {
                let v = value(cur, pos, attached, true, "--select read,search")?;
                *after_select = Some((cur.i, v.clone()));
                names.extend(v.split(',').filter(|s| !s.is_empty()).map(String::from));
            } else {
                while let Some(t) = cur.peek() {
                    if cur.is_clause_start(t, cur.i) {
                        break;
                    }
                    cur.next();
                    names.push(t.to_string());
                }
            }
            if names.is_empty() {
                return Err(cur.err(pos, "name at least one tool to select", "selecting read search"));
            }
            let scope = op.scopes.last_mut().unwrap();
            for n in names {
                if scope.select.contains(&n) {
                    return Err(cur.err(pos, format!("tool `{n}` is selected more than once"), ""));
                }
                scope.select.push(n);
            }
        }
        "all" => {
            if *scope_open {
                op.scopes.last_mut().unwrap().all = true;
            } else if matches!(op.verb.as_str(), "petition" | "banish" | "help" | "fence") {
                op.all = true;
            } else {
                return Err(cur.err(
                    pos,
                    "open a reagent scope with `from REAGENT` (`--from`) before `all`",
                    "from mail all",
                ));
            }
        }
        "version" => {
            let v = value(cur, pos, attached, is_flag, "version 3")?;
            let n = number(&v, cur, pos)?;
            if *scope_open {
                let scope = op.scopes.last_mut().unwrap();
                set_once(&mut scope.version, n, cur, pos, "the reagent version")?;
            } else {
                set_once(&mut op.version, n, cur, pos, "the version")?;
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn push_assignments(out: &mut Vec<String>, lead: &str, map: &BTreeMap<String, String>) {
    if !map.is_empty() {
        out.push(lead.to_string());
        out.extend(map.iter().map(|(k, v)| format!("{k}={v}")));
    }
}

/// Render an operation in one spelling. `parse(render(op, style)) == op`.
pub fn render(op: &Op, style: Style) -> Vec<String> {
    let kw = style == Style::Keyword;
    let mut out = Vec::new();
    let rehearse = kw && op.verb == "invoke" && op.dry_run;
    out.push(if rehearse {
        "rehearse".to_string()
    } else if kw {
        op.verb.clone()
    } else {
        plain_verb(&op.verb).to_string()
    });
    if op.verb == "exhume" && !kw {
        out.push("export".into());
    }
    let correct = !kw && op.verb == "petition" && op.positionals.first().is_some_and(|s| s == "emend");
    out.extend(op.positionals.iter().enumerate().map(|(i, w)| {
        if correct && i == 0 { "correct".to_string() } else { w.clone() }
    }));
    let pair = |out: &mut Vec<String>, k: &str, f: &str, v: &Option<String>| {
        if let Some(v) = v {
            if kw {
                out.push(k.into());
                out.push(v.clone());
            } else {
                out.push(format!("--{f}={v}"));
            }
        }
    };
    if let Some(v) = op.version {
        out.push(if kw {
            "version".into()
        } else {
            "--version".into()
        });
        out.push(v.to_string());
    }
    if op.all {
        out.push(if kw { "all".into() } else { "--all".into() });
    }
    if op.pending_fences {
        out.push(if kw { "pending".into() } else { "--pending".into() });
    }
    pair(&mut out, "through", "model", &op.model);
    pair(&mut out, "through", "through", &op.through);
    push_assignments(&mut out, if kw { "at" } else { "--set" }, &op.settings);
    push_assignments(&mut out, if kw { "reading" } else { "--arg-file" }, &op.arg_files);
    push_assignments(&mut out, if kw { "given" } else { "--arg" }, &op.args);
    pair(&mut out, "as", "name", &op.name);
    pair(&mut out, "session", "session", &op.session);
    pair(&mut out, "to", "task", &op.task);
    for s in &op.scopes {
        if kw {
            out.push("from".into());
            out.push(s.reagent.clone());
        } else {
            out.push(format!("--from={}", s.reagent));
        }
        if let Some(v) = s.version {
            out.push(if kw {
                "version".into()
            } else {
                "--version".into()
            });
            out.push(v.to_string());
        }
        if s.all {
            out.push(if kw { "all".into() } else { "--all".into() });
        } else if !s.select.is_empty() {
            if kw {
                out.push("selecting".into());
                out.extend(s.select.iter().cloned());
            } else {
                out.push(format!("--select={}", s.select.join(",")));
            }
        }
    }
    push_assignments(&mut out, if kw { "on" } else { "--on" }, &op.on);
    push_assignments(&mut out, if kw { "into" } else { "--into" }, &op.into);
    pair(&mut out, "via", "via", &op.via);
    pair(&mut out, "socket", "socket", &op.socket);
    pair(&mut out, "children", "children", &op.children);
    if let Some(n) = op.limit {
        out.push(if kw { "limit".into() } else { "--limit".into() });
        out.push(n.to_string());
    }
    pair(&mut out, "before", "before", &op.before);
    pair(&mut out, "tsa-ca", "tsa-ca", &op.tsa_ca);
    pair(&mut out, "url", "url", &op.url);
    pair(&mut out, "pact", "pact", &op.pact);
    pair(&mut out, "attuning", "attune", &op.attune);
    pair(&mut out, "because", "reason", &op.reason);
    pair(&mut out, "key", "key", &op.key);
    pair(&mut out, "presence", "presence", &op.presence);
    pair(&mut out, "parent", "parent", &op.parent);
    pair(&mut out, "scope", "scope", &op.scope);
    pair(&mut out, "template", "template", &op.template);
    pair(&mut out, "custody", "custody", &op.custody);
    pair(&mut out, "signing", "signing", &op.signing);
    pair(&mut out, "expires", "expires", &op.expires);
    if let Some(n) = op.seq {
        out.push(if kw { "seq".into() } else { "--seq".into() });
        out.push(n.to_string());
    }
    pair(&mut out, "against", "against", &op.against);
    pair(&mut out, "recording", "record", &op.record);
    pair(&mut out, "replaying", "replay", &op.replay);
    pair(&mut out, "ritual", "ritual", &op.dataset_ritual);
    pair(&mut out, "since", "since", &op.dataset_since);
    pair(&mut out, "until", "until", &op.dataset_until);
    pair(&mut out, "outcome", "outcome", &op.dataset_outcome);
    pair(&mut out, "pool", "pool", &op.pool_filter);
    pair(&mut out, "cost-center", "cost-center", &op.cost_center);
    pair(&mut out, "caller", "caller", &op.caller_filter);
    pair(&mut out, "ritual-hash", "ritual-hash", &op.ritual_hash);
    if op.fingerprints_only {
        out.push(if kw { "fingerprints-only".into() } else { "--fingerprints-only".into() });
    }
    pair(&mut out, "repo", "repo", &op.demo_repo);
    pair(&mut out, "since", "since", &op.demo_since);
    if op.boundaries {
        out.push(if kw { "boundaries".into() } else { "--boundaries".into() });
    }
    if op.benchmark {
        out.push(if kw { "benchmark".into() } else { "--benchmark".into() });
    }
    if op.yes {
        out.push(if kw { "yes".into() } else { "--yes".into() });
    }
    if op.strict {
        out.push(if kw {
            "strict".into()
        } else {
            "--strict".into()
        });
    }
    if op.simulate {
        out.push(if kw {
            "simulating".into()
        } else {
            "--simulate".into()
        });
    }
    if op.baseline {
        out.push(if kw {
            "baseline".into()
        } else {
            "--baseline".into()
        });
    }
    if op.live {
        out.push(if kw { "live".into() } else { "--live".into() });
    }
    if op.brief {
        out.push(if kw { "brief".into() } else { "--brief".into() });
    }
    if op.cancel_on_drop {
        out.push(if kw { "tethered".into() } else { "--cancel-on-drop".into() });
    }
    if op.recursive {
        out.push(if kw { "recursive".into() } else { "--recursive".into() });
    }
    if op.check_all {
        if kw {
            out.extend(["check".into(), "all".into()]);
        } else {
            out.push("--check-all".into());
        }
    }
    if op.replace {
        out.push(if kw {
            "replacement".into()
        } else {
            "--replace".into()
        });
    }
    if op.confirm {
        out.push(if kw { "confirm".into() } else { "--confirm".into() });
    }
    if op.diff {
        out.push(if kw { "diff".into() } else { "--diff".into() });
    }
    if op.unbound {
        out.push(if kw { "unbound".into() } else { "--unbound".into() });
    }
    pair(&mut out, "hash", "hash", &op.expected_hash);
    if op.dry_run && !rehearse {
        out.push("--dry-run".into());
    }
    if op.wait {
        if kw {
            out.push("then".into());
            out.push("return".into());
            if op.json {
                out.push("json".into());
            }
        } else {
            out.push("--wait".into());
            if op.json {
                out.push("--json".into());
            }
        }
    } else if op.json {
        if kw {
            out.push("returning".into());
            out.push("json".into());
        } else {
            out.push("--json".into());
        }
    }
    pair(&mut out, "within", "timeout", &op.timeout);
    if !op.argv.is_empty() {
        out.push("--".into());
        out.extend(op.argv.iter().cloned());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Op, ParseError> {
        let args: Vec<String> = s.split_whitespace().map(String::from).collect();
        parse(&args)
    }

    /// Each pair is the same operation on the ritual surface and the plain
    /// surface. The parser must produce identical operations.
    const PAIRS: &[(&str, &str)] = &[
        ("demo yes", "demo --yes"),
        ("demo repo ./checkout since 2026-12-01", "demo --repo ./checkout --since 2026-12-01"),
        ("demo boundaries", "demo --boundaries"),
        ("demo benchmark", "demo --benchmark"),
        ("possess lilith -- claude -c", "launch lilith -- claude -c"),
        ("possess list returning json", "launch list --json"),
        ("possess end po-123 returning json", "launch end po-123 --json"),
        ("possess check returning json", "launch check --json"),
        ("possess check lilith returning json", "launch check lilith --json"),
        (
            "exhume ./runs.jsonl ritual classify since 2026-01-01 until 2026-02-01 outcome returned fingerprints-only replacement returning json",
            "dataset export ./runs.jsonl --ritual classify --since 2026-01-01 --until 2026-02-01 --outcome returned --fingerprints-only --replace --json",
        ),
        ("job work sorting given count=8 lease=5m returning json", "queue work sorting --arg count=8 --arg lease=5m --json"),
        ("job create items.json returning json", "queue create items.json --json"),
        ("job status sorting given offset=100 returning json", "queue status sorting --arg offset=100 --json"),
        ("job item sorting item-1 returning json", "queue item sorting item-1 --json"),
        ("job retry sorting item-1 returning json", "queue retry sorting item-1 --json"),
        (
            "invoke inbox-rite version 3 through ollama/example at temperature=0.2 given count=100 then return json within 5m",
            "run inbox-rite --version 3 --model ollama/example --set temperature=0.2 --arg count=100 --wait --json --timeout 5m",
        ),
        ("invoke inbox-rite given count=100 apply=false", "run inbox-rite --arg count=100 --arg apply=false"),
        ("invoke inbox-rite returning json", "run inbox-rite --json"),
        ("rehearse inbox-rite given count=100", "run inbox-rite --arg count=100 --dry-run"),
        ("invoke r recording ./c.json", "run r --record ./c.json"),
        ("invoke r replaying ./c.json", "run r --replay ./c.json"),
        ("invoke r replaying ./c.json strict", "run r --replay ./c.json --strict"),
        ("invoke r simulating", "run r --simulate"),
        (
            "grant inbox-rite from mail selecting search read on folder=Inbox",
            "allow inbox-rite --from mail --select search,read --on folder=Inbox",
        ),
        (
            "grant inbox-rite from mail selecting move on folder=Inbox into folder=Receipts",
            "allow inbox-rite --from mail --select move --on folder=Inbox --into folder=Receipts",
        ),
        ("grant inbox-rite from mail version 2 all", "allow inbox-rite --from mail --version 2 --all"),
        ("grant inbox-rite confirm", "allow inbox-rite --confirm"),
        ("grant inbox-rite from mail all confirm", "allow inbox-rite --from mail --all --confirm"),
        ("grant inbox-rite confirm hash reviewed", "allow inbox-rite --confirm --hash reviewed"),
        ("grant confirm confirm hash reviewed", "allow confirm --confirm --hash reviewed"),
        ("grant hash from file selecting read_text on root=/tmp hash reviewed",
         "allow hash --from file --select read_text --on root=/tmp --hash reviewed"),
        ("invoke strict replaying ./c.json strict", "run strict --replay ./c.json --strict"),
        ("petition permit p-123 unbound", "approval permit p-123 --unbound"),
        ("grant scan from file selecting read_text on under=/home/me/Work", "allow scan --from file --select read_text --under /home/me/Work"),
        ("revoke inbox-rite from mail selecting move", "disallow inbox-rite --from=mail --select=move"),
        ("inscribe check all returning json", "save --check-all --json"),
        ("inscribe ./r.yaml as inbox-rite replacement", "save ./r.yaml --name inbox-rite --replace"),
        ("efface inbox-rite", "unsave inbox-rite"),
        ("efface inbox-rite version 2 returning json", "unsave inbox-rite --version 2 --json"),
        ("assay inbox-rite against ./set.yaml baseline", "test inbox-rite --against ./set.yaml --baseline"),
        ("assay inbox-rite against ./set.yaml live", "test inbox-rite --against ./set.yaml --live"),
        ("await s-1 within 30s then return", "wait s-1 --wait --timeout 30s"),
        ("await s-1 within 20s", "wait s-1 --timeout 20s"),
        ("grimoire read inbox-rite version 2", "rituals read inbox-rite --version 2"),
        ("elegy s-1 returning json", "record s-1 --json"),
        ("validate ./r.yaml returning json", "compile ./r.yaml --json"),
        ("petition permit all", "approval permit --all"),
        ("petition permit all through p-123", "approval permit --all --through p-123"),
        ("identity", "whoami"),
        ("epitaph s-1", "receipt s-1"),
        ("witness accept b key ed25519:x", "witness accept b --key ed25519:x"),
        ("presence enroll key ./id_ed25519_sk.pub", "presence enroll --key ./id_ed25519_sk.pub"),
        ("presence status", "presence status"),
        ("presence remove sk-ed25519:abc presence ./id_ed25519_sk", "presence remove sk-ed25519:abc --presence ./id_ed25519_sk"),
        ("presence reset", "presence reset"),
        ("grant inbox-rite confirm hash reviewed presence ./id_ed25519_sk", "allow inbox-rite --confirm --hash reviewed --presence ./id_ed25519_sk"),
        ("verify ./c.json tsa-ca ./ca.pem", "verify ./c.json --tsa-ca ./ca.pem"),
        ("listen 0.0.0.0:7744", "serve-signed 0.0.0.0:7744"),
        ("mcp as codex via lab", "mcp --name codex --via lab"),
        ("familiar add codex key ed25519:x", "agent add codex --key ed25519:x"),
        ("familiar allow codex total-receipt route-form", "agent allow codex total-receipt route-form"),
        ("familiar allow codex pact order-parts", "agent allow codex --pact order-parts"),
        ("familiar allow codex attuning loom", "agent allow codex --attune loom"),
        ("familiar withdraw codex attuning loom", "agent withdraw codex --attune loom"),
        ("pact offer b ./terms.yaml", "contract offer b ./terms.yaml"),
        ("pact offer b ./terms.yaml as orders", "contract offer b ./terms.yaml --name orders"),
        ("pact fetch b", "contract fetch b"),
        ("pact list", "contract list"),
        ("pact show order-parts", "contract show order-parts"),
        ("pact agree order-parts", "contract agree order-parts"),
        ("pact decline order-parts because too-dear", "contract decline order-parts --reason too-dear"),
        ("pact call order-parts given amount=5", "contract call order-parts --arg amount=5"),
        ("pact accept order-parts 3", "contract accept order-parts 3"),
        ("pact reject order-parts 3 because late", "contract reject order-parts 3 --reason late"),
        ("pact history order-parts", "contract history order-parts"),
        ("pact export order-parts ./t.json", "contract export order-parts ./t.json"),
        ("pact admit m key ed25519:x", "contract admit m --key ed25519:x"),
        ("pact limit order-parts tool_calls=3", "contract limit order-parts tool_calls=3"),
        ("pact end order-parts because done", "contract end order-parts --reason done"),
        ("pact status order-parts 3", "contract status order-parts 3"),
        ("peer add b url http://h:1 key ed25519:x", "peers add b --url http://h:1 --key ed25519:x"),
        ("petition deny p-1 p-2", "approval deny p-1 p-2"),
        ("petition emend p-1 category=dining", "approval correct p-1 category=dining"),
        ("petition emend p-1 p-2 classify.category=dining", "approval correct p-1 p-2 classify.category=dining"),
        ("petition emend p-1 category=dining returning json", "approval correct p-1 category=dining --json"),
        ("offering", "proposal"),
        ("offering list returning json", "proposal list --json"),
        ("offering show pr-1", "proposal show pr-1"),
        ("offering show pr-1 returning json", "proposal show pr-1 --json"),
        ("offering accept pr-1 returning json", "proposal accept pr-1 --json"),
        ("offering reject pr-1", "proposal reject pr-1"),
        ("glean classify-message 10 against ./set.yaml", "sample classify-message 10 --against ./set.yaml"),
        ("drill route-form against ./d.yaml", "cases route-form --against ./d.yaml"),
        ("attune loom/qwen", "probe loom/qwen"),
        ("attune loom/qwen returning json", "probe loom/qwen --json"),
        ("drill scan against ./d.yaml given root=/home/me/Work", "cases scan --against ./d.yaml --arg root=/home/me/Work"),
        ("invoke bench reading gold=./g.json", "run bench --arg-file gold=./g.json"),
        ("invoke bench then return json brief", "run bench --wait --json --brief"),
        ("elegy s-1 brief returning json", "record s-1 --brief --json"),
        ("rite start ./r.yaml reading hunts=./h.json given n=2", "workflow start ./r.yaml --arg-file hunts=./h.json --arg n=2"),
        ("graveyard children s-1 returning json", "history --children s-1 --json"),
        ("grant check bughunt-bench", "allow check bughunt-bench"),
        ("help all", "help --all"),
        ("fence list all returning json", "reconcile list --all --json"),
        ("fence list pending returning json", "reconcile list --pending --json"),
        ("grant list returning json", "allow list --json"),
        ("grant list inbox-rite returning json", "allow list inbox-rite --json"),
        ("grant list from mail selecting read", "allow list --from mail --select read"),
        ("invoke bench then return tethered", "run bench --wait --cancel-on-drop"),
        ("banish all", "stop --all"),
        ("graveyard children s-1 recursive", "history --children s-1 --recursive"),
        ("history limit 100 before s-1 returning json", "history --limit 100 --before s-1 --json"),
        ("graveyard limit 100 before s-1 returning json", "history --limit 100 --before s-1 --json"),
        ("pool", "pools"),
        ("pool list returning json", "pools list --json"),
        ("pool draws compute returning json", "pools draws compute --json"),
        (
            "pool draws pool compute cost-center cc-100 caller familiar:scout ritual-hash abc123 limit 25 returning json",
            "pools draws --pool compute --cost-center cc-100 --caller familiar:scout --ritual-hash abc123 --limit 25 --json",
        ),
        (
            "pool kill compute presence ./id_ed25519_sk returning json",
            "pools kill compute --presence ./id_ed25519_sk --json",
        ),
    ];

    #[test]
    fn pool_clauses_pair_and_reject_invalid_combinations() {
        let by_pos = p("pool draws compute cost-center cc-1").unwrap();
        assert_eq!(by_pos.positionals, vec!["draws", "compute"]);
        assert_eq!(by_pos.cost_center.as_deref(), Some("cc-1"));

        let by_flag = p("pools draws --pool compute --cost-center cc-1 --caller familiar:scout --ritual-hash h1 --limit 10").unwrap();
        assert_eq!(by_flag.positionals, vec!["draws"]);
        assert_eq!(by_flag.pool_filter.as_deref(), Some("compute"));
        assert_eq!(by_flag.cost_center.as_deref(), Some("cc-1"));
        assert_eq!(by_flag.caller_filter.as_deref(), Some("familiar:scout"));
        assert_eq!(by_flag.ritual_hash.as_deref(), Some("h1"));
        assert_eq!(by_flag.limit, Some(10));

        // Scoped draw words remain valid pool names under `pool kill`.
        for reserved in ["pool", "cost-center", "caller", "ritual-hash", "limit"] {
            let kill = p(&format!("pool kill {reserved}")).unwrap();
            assert_eq!(kill.positionals, vec!["kill", reserved]);
        }

        // Reject positional + --pool together, extra args on list/kill, and draw filters outside `pool draws`.
        for bad in [
            "pools draws compute --pool other",
            "pool draws compute pool compute",
            "pools list extra",
            "pools kill a b",
            "pools list --cost-center cc-1",
            "pools kill compute --cost-center cc-1",
            "run r --cost-center cc-1",
        ] {
            assert!(p(bad).is_err(), "expected error for `{bad}`");
        }
    }

    #[test]
    fn attune_takes_exactly_one_model() {
        for (cmd, needle) in [
            ("attune", "attune takes one <provider>/<model>"),
            ("probe --json", "probe takes one <provider>/<model>"),
            ("attune loom/qwen loom/other", "attune takes one <provider>/<model>"),
            ("probe loom/qwen loom/other", "probe takes one <provider>/<model>"),
        ] {
            let msg = p(cmd).unwrap_err().msg;
            assert!(msg.contains(needle), "{cmd}: {msg}");
        }
        assert!(p("probe loom/qwen --dry-run").unwrap_err().msg.contains("only the JSON"));
    }

    #[test]
    fn a_second_bare_tool_after_select_suggests_commas() {
        let e = p("allow r --from file --select list read_text").unwrap_err();
        assert!(e.msg.contains("name several tools with commas"), "{e:?}");
        assert_eq!(e.hint, "--select list,read_text");
        assert!(p("allow r --from file --select list,read_text").is_ok());
        // Elsewhere a stray word keeps the general message.
        assert!(p("allow r --from file stray").unwrap_err().msg.contains("isn't a clause of `allow`"));
    }

    #[test]
    fn tethered_needs_a_waiting_client() {
        assert!(p("run bench --wait --cancel-on-drop").unwrap().cancel_on_drop);
        assert!(p("run bench --cancel-on-drop").is_err());
    }

    #[test]
    fn children_belongs_to_history() {
        assert_eq!(p("history --children s-9").unwrap().children.as_deref(), Some("s-9"));
        assert!(p("invoke r children s-9").is_err());
    }

    #[test]
    fn pact_clauses_belong_to_their_verbs() {
        assert!(p("invoke r pact x").is_err(), "`pact` is a clause of familiar allow only");
        assert!(p("invoke r because x").is_err(), "`because` is a clause of pact only");
        let op = p("familiar allow codex pact order-parts").unwrap();
        assert_eq!(op.pact.as_deref(), Some("order-parts"));
        let op = p("pact reject order-parts 3 because late").unwrap();
        assert_eq!(op.reason.as_deref(), Some("late"));
        assert_eq!(op.positionals, vec!["reject", "order-parts", "3"]);
    }

    #[test]
    fn attuning_requires_familiar_grant_action() {
        assert!(p("familiar allow codex attuning loom").is_ok());
        assert!(p("familiar withdraw codex --attune loom").is_ok());
        assert!(p("familiar disallow codex --attune loom").is_ok());
        assert!(p("familiar new codex --attune loom").is_err());
        assert!(p("run recipe attuning loom").is_err());
        assert!(p("familiar allow codex attuning loom --attune openai").is_err());
    }

    #[test]
    fn proposal_actions_are_positional() {
        let op = p("proposal accept pr-1 --json").unwrap();
        assert_eq!(op.verb, "offering");
        assert_eq!(op.positionals, vec!["accept", "pr-1"]);
        assert!(op.json);
        // Review decides one proposal at a time and carries no reason.
        assert!(p("proposal reject pr-1 because no").is_err());
        assert!(p("proposal accept all").is_err(), "`all` is not a proposal clause");
        assert!(p("proposal accept --all").is_err(), "`all` is not a proposal clause");
    }

    #[test]
    fn scoped_clause_words_are_valid_names() {
        for name in ["confirm", "diff", "hash", "strict", "unbound", "yes", "repo", "since", "boundaries", "benchmark"] {
            let commands = [
                (format!("allow {name} --from file --select read_text --on root=/tmp"), vec![name]),
                (format!("run {name}"), vec![name]),
                (format!("allow check {name}"), vec!["check", name]),
                (format!("familiar show {name}"), vec!["show", name]),
                (format!("peer remove {name}"), vec!["remove", name]),
                (format!("org show {name}"), vec!["show", name]),
            ];
            for (command, positionals) in commands {
                let op = p(&command).unwrap_or_else(|e| panic!("{command}: {e}"));
                assert_eq!(op.positionals, positionals, "{command}");
            }
        }
    }

    #[test]
    fn scoped_clause_spellings_reject_other_commands() {
        assert!(p("allow check --confirm").unwrap().confirm);
        assert!(!p("allow check confirm").unwrap().confirm);
        let deny = p("petition deny p-1 unbound").unwrap();
        assert_eq!(deny.positionals, ["deny", "p-1", "unbound"]);
        assert!(!deny.unbound);
        for command in [
            "run r confirm", "run r --confirm", "run r hash H", "run r --hash H",
            "drill r strict", "drill r --strict",
            "run r unbound", "petition deny p-1 --unbound",
            "run r yes", "run r --yes",
        ] {
            assert!(p(command).is_err(), "{command}");
        }
    }

    #[test]
    fn spellings_agree() {
        for (kw, fl) in PAIRS {
            let a = p(kw).unwrap_or_else(|e| panic!("{kw}: {e}"));
            let b = p(fl).unwrap_or_else(|e| panic!("{fl}: {e}"));
            assert_eq!(a, b, "\n  keyword: {kw}\n  flag:    {fl}");
        }
    }

    #[test]
    fn emend_and_correct_are_one_subcommand_in_either_verb_spelling() {
        let op = p("petition emend p-1 category=dining").unwrap();
        assert_eq!(op.positionals, ["emend", "p-1", "category=dining"]);
        for cmd in ["petition correct p-1 category=dining", "approval emend p-1 category=dining"] {
            assert_eq!(p(cmd).unwrap(), op, "{cmd}");
        }
        assert_eq!(render(&op, Style::Flag)[..2], ["approval".to_string(), "correct".to_string()]);
        assert_eq!(render(&op, Style::Keyword)[..2], ["petition".to_string(), "emend".to_string()]);
    }

    #[test]
    fn emend_needs_ids_then_fields_and_never_all() {
        for (kw, fl, needle) in [
            ("petition emend p-1", "approval correct p-1", "FIELD=VALUE"),
            ("petition emend category=dining", "approval correct category=dining", "petition IDs"),
            ("petition emend", "approval correct", "petition IDs"),
            ("petition emend p-1 category=dining p-2", "approval correct p-1 category=dining p-2", "p-2"),
            ("petition emend p-1 category=dining all", "approval correct p-1 category=dining --all", "not all"),
        ] {
            for cmd in [kw, fl] {
                let e = p(cmd).expect_err(cmd);
                assert!(e.msg.contains(needle), "{cmd}: {e:?}");
            }
        }
    }

    #[test]
    fn render_round_trips() {
        for (kw, _) in PAIRS {
            let op = p(kw).unwrap();
            for style in [Style::Keyword, Style::Flag] {
                let again =
                    parse(&render(&op, style)).unwrap_or_else(|e| panic!("{kw} as {style:?}: {e}"));
                assert_eq!(op, again, "{kw} as {style:?}");
            }
        }
    }

    #[test]
    fn retired_essence_flag_points_to_session_mana_spelling() {
        for cmd in ["session scratch --essence requests=2", "imbue m-1 --essence=requests=2"] {
            let message = p(cmd).unwrap_err().to_string();
            assert!(message.contains("mana:") && message.contains("--arg"), "{message}");
        }
    }

    #[test]
    fn spellings_mix() {
        let a = p("invoke inbox-rite given count=5 --wait --json").unwrap();
        let b = p("invoke inbox-rite given count=5 then return json").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn duplicates_across_spellings_are_errors() {
        assert!(p("invoke r through a --model b").is_err());
        assert!(p("invoke r given count=1 --arg count=2").is_err());
        // An input comes from the command line or from a file, never both.
        assert!(p("invoke r given gold=1 reading gold=./g.json").is_err());
        assert!(p("invoke r --arg-file gold=./a.json --arg-file gold=./b.json").is_err());
        assert!(p("invoke r returning json then return json").is_err());
        assert!(p("invoke r --wait then return").is_err());
    }

    #[test]
    fn scoping_rules() {
        assert!(p("invoke r within 5m").is_err(), "timeout needs a wait");
        assert!(
            p("grant r selecting read").is_err(),
            "selection needs a scope"
        );
        assert!(p("grant r from mail all selecting read").is_err());
        let op = p("grant r version 2 from mail version 3 selecting read").unwrap();
        assert_eq!(op.version, Some(2));
        assert_eq!(op.scopes[0].version, Some(3));
    }

    #[test]
    fn flags_escape_keyword_shaped_names() {
        // A tool literally named `all` or `from` cannot be selected by keyword.
        let op = p("grant r --from mail --select from,all").unwrap();
        assert_eq!(op.scopes[0].select, vec!["from", "all"]);
        assert!(!op.scopes[0].all);
        // The target is positional even when spelled like a keyword.
        let op = p("invoke through --arg x=1").unwrap();
        assert_eq!(op.positionals, vec!["through"]);
        // Keyword-shaped values are data in a value position.
        let op = p("invoke r given text=through").unwrap();
        assert_eq!(op.args["text"], "through");
        let op = p("inscribe ./r.yaml --name=through").unwrap();
        assert_eq!(op.name.as_deref(), Some("through"));
    }

    #[test]
    fn no_shortcut_flags() {
        assert!(p("invoke r --temperature 0.2").is_err());
        assert!(p("invoke r --count 100").is_err());
    }

    #[test]
    fn errors_point_at_the_token() {
        let e = p("invoke r given count=1 nonsense").unwrap_err();
        assert_eq!(e.pos, 4);
        assert_eq!(e.token, "nonsense");
    }

    #[test]
    fn manual_summon_paired_spellings() {
        assert_eq!(
            p("summon scratch through mock/keyword given time=5m returning json").unwrap(),
            p("session scratch --model mock/keyword --arg time=5m --json").unwrap(),
        );
        assert_eq!(
            p("soul m-1 to concise").unwrap(),
            p("system m-1 --task concise").unwrap(),
        );
        assert_eq!(
            p("bind m-1 as notes file ./notes.txt").unwrap(),
            p("attach m-1 --name notes --file ./notes.txt").unwrap(),
        );
        assert_eq!(
            p("imbue m-1 at temperature=0.2 given time=2m requests=2").unwrap(),
            p("configure m-1 --set temperature=0.2 --arg time=2m --arg requests=2").unwrap(),
        );
        assert_eq!(
            p("bid m-1 to summarize schema '{\"type\":\"object\"}' returning json").unwrap(),
            p("ask m-1 --task summarize --schema '{\"type\":\"object\"}' --json").unwrap(),
        );
        assert_eq!(
            p("lethe m-1 version 2 returning json").unwrap(),
            p("forget m-1 --version 2 --json").unwrap(),
        );
        assert_eq!(
            p("inscribe my-rite session m-1 replacement returning json").unwrap(),
            p("save my-rite --session m-1 --replace --json").unwrap(),
        );
        assert_eq!(
            p("sweep my-rite against ./sweep.yaml live returning json").unwrap(),
            p("experiment my-rite --against ./sweep.yaml --live --json").unwrap(),
        );
        assert_eq!(
            p("judge x-1 against my-touchstone returning json").unwrap(),
            p("score x-1 --against my-touchstone --json").unwrap(),
        );
        assert_eq!(
            p("weigh x-1 against x-2 returning json").unwrap(),
            p("rank x-1 --against x-2 --json").unwrap(),
        );
        assert_eq!(
            p("fence apply fk-1 returning json").unwrap(),
            p("reconcile apply fk-1 --json").unwrap(),
        );
        assert_eq!(
            p("reliquary publish my-ritual version 2 returning json").unwrap(),
            p("registry publish my-ritual --version 2 --json").unwrap(),
        );
        assert_eq!(
            p("reliquary import pack.json key ed25519:abc replacement returning json").unwrap(),
            p("registry import pack.json --key ed25519:abc --replace --json").unwrap(),
        );
        assert_eq!(
            p("rite start release.yaml given repo=summonr returning json").unwrap(),
            p("workflow start release.yaml --arg repo=summonr --json").unwrap(),
        );
        assert_eq!(
            p("rite falsify rite-1 base_ok because broken returning json").unwrap(),
            p("workflow falsify rite-1 base_ok --reason broken --json").unwrap(),
        );
    }

    #[test]
    fn every_verb_declares_positional_arity() {
        let verb_names: Vec<&str> = VERBS.iter().map(|(r, _, _, _)| *r).collect();
        let arity_names: Vec<&str> = ARITY.iter().map(|(r, _)| *r).collect();
        assert_eq!(verb_names, arity_names);
    }

    #[test]
    fn surplus_positionals_are_refused_in_both_spellings() {
        for (kw, kw_needle, fl, fl_needle, bad_word) in [
            ("banish s-1 s-2", "banish takes one summon", "stop s-1 s-2", "stop takes one summon", "s-2"),
            ("banish s-1 all", "banish --all", "stop s-1 --all", "stop --all", "s-1"),
            ("grimoire read a b", "grimoire read takes one ritual name", "rituals read a b", "rituals read takes one ritual name", "b"),
            ("invoke a b", "invoke takes one ritual name or file", "run a b", "run takes one ritual name or file", "b"),
            ("efface a b", "efface takes one ritual name", "unsave a b", "unsave takes one ritual name", "b"),
            ("validate a.yaml b.yaml", "validate takes one ritual file", "compile a.yaml b.yaml", "compile takes one ritual file", "b.yaml"),
            ("grant check r extra", "grant check takes at most one ritual name", "allow check r extra", "allow check takes at most one ritual name", "extra"),
            ("grant a b from mail all", "grant takes one ritual name", "allow a b --from mail --all", "allow takes one ritual name", "b"),
            ("circle extra", "circle takes no positional arguments", "list extra", "list takes no positional arguments", "extra"),
            ("await s-1 s-2", "await takes one summon", "wait s-1 s-2", "wait takes one summon", "s-2"),
            ("elegy s-1 s-2", "elegy takes one summon", "record s-1 s-2", "record takes one summon", "s-2"),
            ("ledger s-1 s-2", "ledger takes one summon", "logs s-1 s-2", "logs takes one summon", "s-2"),
        ] {
            for (cmd, needle) in [(kw, kw_needle), (fl, fl_needle)] {
                let e = p(cmd).expect_err(cmd);
                assert_eq!(e.token, bad_word, "{cmd}: {e:?}");
                assert!(
                    e.msg.contains(bad_word) && e.msg.contains(needle),
                    "{cmd}: {e:?}"
                );
            }
        }
        // Commands that accept multiple positionals still parse identically in both spellings.
        for (kw, fl) in [
            ("petition permit p-1 p-2", "approval permit p-1 p-2"),
            ("petition deny p-1 p-2 p-3", "approval deny p-1 p-2 p-3"),
            ("grant check r", "allow check r"),
            ("grant check", "allow check"),
            ("banish s-1", "stop s-1"),
            ("grimoire read a", "rituals read a"),
        ] {
            assert_eq!(p(kw).unwrap(), p(fl).unwrap(), "{kw} vs {fl}");
        }
    }

    #[test]
    fn arity_errors_name_the_typed_verb_with_matching_messages() {
        let occult = p("invoke a b").unwrap_err();
        let plain = p("run a b").unwrap_err();
        assert_eq!(occult.msg, "unexpected word `b`: invoke takes one ritual name or file");
        assert_eq!(plain.msg, "unexpected word `b`: run takes one ritual name or file");
        assert_eq!(occult.msg.replace("invoke", "run"), plain.msg);
    }

    #[test]
    fn clause_keyword_in_target_position_is_refused_in_both_spellings() {
        for (kw, fl, clause) in [
            ("invoke given count=10", "run given count=10", "given"),
            ("invoke reading form=./f.txt", "run reading form=./f.txt", "reading"),
            ("invoke through ollama/qwen3:4b", "run through ollama/qwen3:4b", "through"),
            ("invoke returning json", "run returning json", "returning"),
            ("invoke simulating", "run simulating", "simulating"),
            ("grant from mail all", "allow from mail --all", "from"),
            ("drill against ./d.yaml", "cases against ./d.yaml", "against"),
            ("assay against ./set.yaml", "test against ./set.yaml", "against"),
        ] {
            for cmd in [kw, fl] {
                let e = p(cmd).expect_err(cmd);
                assert_eq!(e.pos, 1, "{cmd}: {e:?}");
                assert_eq!(e.token, clause, "{cmd}: {e:?}");
                assert_eq!(
                    e.msg,
                    format!("give a ritual name before the clause `{clause}`"),
                    "{cmd}: {e:?}"
                );
            }
        }
        // Also refused on rehearse, stop/banish, and stray keyword after flags.
        let e = p("rehearse given count=10").unwrap_err();
        assert_eq!(e.msg, "give a ritual name before the clause `given`");
        let e = p("banish returning json").unwrap_err();
        assert_eq!(e.msg, "give a summon ID before the clause `returning`");
        let e = p("stop returning json").unwrap_err();
        assert_eq!(e.msg, "give a summon ID before the clause `returning`");
        assert!(p("run --arg count=10 given").is_err());
        assert!(p("invoke given count=10").is_err());
        // Optional-target verbs (`summon`/`session`) and `banish all` keep working.
        assert_eq!(
            p("summon through mock/keyword returning json").unwrap(),
            p("session --model mock/keyword --json").unwrap(),
        );
        assert_eq!(p("banish all").unwrap(), p("stop --all").unwrap());
    }

    #[test]
    fn arity_tracks_operands_the_dispatcher_actually_uses() {
        for cmd in [
            "history ritual",
            "graveyard ritual",
            "epitaph verify proof.json surplus",
            "receipt verify proof.json surplus",
            "petition permit p-1 all",
            "approval deny p-1 --all",
            "session first --name second",
            "bid m-1 first to second",
            "ask m-1 first --task second",
        ] {
            assert!(p(cmd).is_err(), "{cmd}");
        }
        for cmd in ["help version --json", "--help session", "help pact"] {
            assert_eq!(p(cmd).unwrap().positionals.len(), 1, "{cmd}");
        }
        assert!(p("invoke x then return json --help --json").is_err());
        assert!(p("invoke --help returning json then return json").is_err());
        assert!(p("run --help --wait returning json").is_err());
        assert!(p("epitaph verify proof.json").is_ok());
        assert!(p("petition permit p-1 p-2").is_ok());
    }

    #[test]
    fn words_after_help_follow_normal_clause_errors_in_both_spellings() {
        for (kw, fl, needle) in [
            ("invoke --help extra", "run --help extra", "isn't a clause of"),
            ("invoke --help --help", "run --help --help", "more than once"),
            ("invoke -h -h", "run --help -h", "more than once"),
            ("invoke --help --help-cases-unknown", "run --help --help-cases-unknown", "isn't a clause of"),
            ("invoke --help returning json returning json", "run --help --json --json", "more than once"),
            ("invoke --json --help --json", "run --json --help --json", "more than once"),
            ("invoke --help=1", "run --help=1", "does not take a value"),
        ] {
            for cmd in [kw, fl] {
                let e = p(cmd).expect_err(cmd);
                assert!(e.msg.contains(needle), "{cmd}: {e:?}");
            }
        }
        // Plain `--help` / `-h` and valid `--json` / `returning json` after `--help` still succeed.
        for (kw, fl) in [
            ("invoke --help", "run --help"),
            ("invoke -h", "run -h"),
            ("invoke --help returning json", "run --help --json"),
        ] {
            let a = p(kw).unwrap();
            let b = p(fl).unwrap();
            assert_eq!(a, b, "{kw} vs {fl}");
            assert!(a.help);
        }
    }

    #[test]
    fn unknown_verb_suggests_nearest_command_and_two_word_forms() {
        let e = p("status").unwrap_err();
        assert!(e.msg.contains("did you mean `summonr core status`?"), "{e:?}");
        let rendered = e.to_string();
        assert!(!rendered.starts_with("argument "), "{rendered}");
        assert!(rendered.contains("(argument 1)"), "{rendered}");
        assert!(rendered.contains("usage: summonr core status"), "{rendered}");

        for cmd in ["ps", "summons"] {
            let e = p(cmd).unwrap_err();
            assert!(e.msg.contains("did you mean `summonr circle`?"), "{cmd}: {e:?}");
        }

        for (typo, expected) in [
            ("inscrib", "summonr inscribe"),
            ("grimoir", "summonr grimoire"),
            ("banis", "summonr banish"),
        ] {
            let e = p(typo).unwrap_err();
            assert!(
                e.msg.contains(&format!("did you mean `{expected}`?")),
                "{typo}: {e:?}"
            );
        }

        let e = p("xyzzyplugh").unwrap_err();
        assert!(!e.msg.contains("did you mean"), "{e:?}");
        assert!(e.msg.contains("summonr help"), "{e:?}");
        assert_eq!(e.hint, "summonr help");
        assert!(e.to_string().contains("\n  run `summonr help`"), "{e}");

        // Authority commands are never suggested for mistyped top-level words.
        for word in ["permit", "deny", "emend", "correct"] {
            let e = p(word).unwrap_err();
            assert!(!e.msg.contains("petition"), "{word}: {e:?}");
        }

        // Subcommand slots on `help` never suggest unrelated keywords like `then`.
        let e = p("help org tree").unwrap_err();
        assert!(!e.msg.contains("did you mean"), "{e:?}");
        assert!(!e.msg.contains("then"), "{e:?}");
    }

    #[test]
    fn unknown_clause_suggests_nearest_flag_or_keyword() {
        let e = p("allow r --frm file").unwrap_err();
        assert!(
            e.msg.contains("`--frm` isn't a clause of `allow` (did you mean `--from`?)"),
            "{e:?}"
        );
        let rendered = e.to_string();
        assert!(!rendered.starts_with("argument "), "{rendered}");
        assert!(rendered.contains("(argument 3)"), "{rendered}");

        let e = p("invoke r givn x=1").unwrap_err();
        assert!(
            e.msg.contains("`givn` isn't a clause of `invoke` (did you mean `given`?)"),
            "{e:?}"
        );

        let e = p("allow r --zzzzz").unwrap_err();
        assert!(!e.msg.contains("did you mean"), "{e:?}");
        assert!(e.msg.contains("summonr help allow"), "{e:?}");
    }

    #[test]
    fn org_clauses_have_both_spellings() {
        let kw_tpl = "org charter summoner kash key ed25519:AAA parent root template admin custody device signing root.key expires 30d seq 2";
        let fl_tpl = "org charter summoner kash --key ed25519:AAA --parent root --template admin --custody device --signing root.key --expires 30d --seq 2";
        let a = p(kw_tpl).unwrap();
        let b = p(fl_tpl).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.parent.as_deref(), Some("root"));
        assert_eq!(a.template.as_deref(), Some("admin"));
        assert_eq!(a.custody.as_deref(), Some("device"));
        assert_eq!(a.signing.as_deref(), Some("root.key"));
        assert_eq!(a.expires.as_deref(), Some("30d"));
        assert_eq!(a.seq, Some(2));
        for style in [Style::Keyword, Style::Flag] {
            let rendered = render(&a, style);
            assert_eq!(parse(&rendered).unwrap(), a);
        }

        let kw_scope = "org charter familiar codex key ed25519:BBB parent kash scope codex.json custody hosted signing kash.key";
        let fl_scope = "org charter familiar codex --key ed25519:BBB --parent kash --scope codex.json --custody hosted --signing kash.key";
        assert_eq!(p(kw_scope).unwrap(), p(fl_scope).unwrap());
    }

    #[test]
    fn org_charter_needs_key_parent_and_one_of_scope_or_template() {
        // Missing key
        assert!(p("org charter summoner kash parent root template admin custody device signing root.key").is_err());
        // Missing parent
        assert!(p("org charter summoner kash key ed25519:AAA template admin custody device signing root.key").is_err());
        // Missing scope and template
        assert!(p("org charter summoner kash key ed25519:AAA parent root custody device signing root.key").is_err());
        // Missing custody
        assert!(p("org charter summoner kash key ed25519:AAA parent root template admin signing root.key").is_err());
        // Missing signing
        assert!(p("org charter summoner kash key ed25519:AAA parent root template admin custody device").is_err());
    }

    #[test]
    fn scope_and_template_together_is_an_error() {
        assert!(p("org charter summoner kash key ed25519:AAA parent root scope s.json template admin custody device signing root.key").is_err());
        assert!(p("org charter summoner kash --key ed25519:AAA --parent root --scope s.json --template admin --custody device --signing root.key").is_err());
    }

    #[test]
    fn org_charter_keywords_remain_names_elsewhere() {
        let grant = p("allow parent --from mail --select locate").unwrap();
        assert_eq!(grant.positionals, ["parent"]);
        assert_eq!(grant.scopes[0].select, ["locate"]);
        assert_eq!(p("run template").unwrap().positionals, ["template"]);
        for name in ORG_CHARTER_KEYWORDS {
            assert_eq!(p(&format!("run {name}")).unwrap().positionals, [*name]);
            assert_eq!(p(&format!("org show {name}")).unwrap().positionals, ["show", *name]);
            assert_eq!(p(&format!("familiar allow {name} template")).unwrap().positionals,
                ["allow", *name, "template"]);
            assert_eq!(p(&format!("peer remove {name}")).unwrap().positionals, ["remove", *name]);
            assert!(p(&format!("org show alice --{name} unused")).is_err());
        }
    }

    #[test]
    fn possess_and_launch_parse_identically() {
        let a = p("possess lilith -- claude -c --help").unwrap();
        let b = p("launch lilith -- claude -c --help").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.verb, "possess");
        assert_eq!(a.positionals, ["lilith"]);
        assert_eq!(a.argv, ["claude", "-c", "--help"]);
        assert!(!a.help);
    }

    #[test]
    fn possess_requires_double_dash() {
        let err = p("possess lilith claude").unwrap_err();
        assert!(err.msg.contains("--"), "{err:?}");
        let err2 = p("launch lilith").unwrap_err();
        assert!(err2.msg.contains("--"), "{err2:?}");
        let err3 = p("launch lilith --").unwrap_err();
        assert!(err3.msg.contains("--"), "{err3:?}");
    }

    #[test]
    fn possess_list_and_end_pair() {
        assert_eq!(p("possess list").unwrap(), p("launch list").unwrap());
        assert_eq!(p("possess list returning json").unwrap(), p("launch list --json").unwrap());
        assert_eq!(p("possess end po-123").unwrap(), p("launch end po-123").unwrap());
        assert_eq!(p("possess end po-123 returning json").unwrap(), p("launch end po-123 --json").unwrap());
    }

    #[test]
    fn possess_check_pairs() {
        assert_eq!(p("possess check").unwrap(), p("launch check").unwrap());
        assert_eq!(p("possess check returning json").unwrap(), p("launch check --json").unwrap());
        assert_eq!(p("possess check lilith").unwrap(), p("launch check lilith").unwrap());
        assert_eq!(
            p("possess check lilith returning json").unwrap(),
            p("launch check lilith --json").unwrap()
        );
        assert!(p("launch check a b").is_err());
        assert!(p("launch check -- true").is_err());
    }

    #[test]
    fn grant_confirm_diff_pairs() {
        let kw = p("grant inbox-triage confirm diff").unwrap();
        let fl = p("allow inbox-triage --confirm --diff").unwrap();
        assert_eq!(kw, fl);
        assert!(kw.confirm);
        assert!(kw.diff);
        let kw_h = p("grant inbox-triage confirm hash abc123 diff").unwrap();
        let fl_h = p("allow inbox-triage --confirm --hash abc123 --diff").unwrap();
        assert_eq!(kw_h, fl_h);
        assert_eq!(kw_h.expected_hash.as_deref(), Some("abc123"));
        assert!(kw_h.diff);
        // `diff` is rejected without `confirm` or on other verbs.
        assert!(p("allow inbox-triage --diff").is_err());
        assert!(p("run inbox-triage --diff").is_err());
        assert!(p("run inbox-triage diff").is_err());
    }

    #[test]
    fn sweep_live_pairs() {
        let a = p("sweep ./sweep.yaml live").unwrap();
        let b = p("experiment ./sweep.yaml --live").unwrap();
        assert_eq!(a, b);
        assert!(a.live);
        assert_eq!(a.verb, "sweep");
    }

    #[test]
    fn demo_benchmark_conflict_mentions_benchmark() {
        let err = p("demo --benchmark --repo .").unwrap_err();
        assert!(err.msg.contains("--benchmark"), "{err:?}");
        let err2 = p("demo --benchmark --boundaries").unwrap_err();
        assert!(err2.msg.contains("--benchmark"), "{err2:?}");
    }

    #[test]
    fn advertised_usage_forms_parse() {
        // approval / petition permit --all --through ID
        let a = p("approval permit --all --through p-123").unwrap();
        let b = p("petition permit all through p-123").unwrap();
        assert_eq!(a, b);
        assert!(a.all);
        assert_eq!(a.through.as_deref(), Some("p-123"));

        // pact call with given + then return / --wait
        let c = p("pact call my-pact given x=1 then return").unwrap();
        let d = p("pact call my-pact --arg x=1 --wait").unwrap();
        assert_eq!(c, d);
        assert!(c.wait);
        assert_eq!(c.args.get("x").map(String::as_str), Some("1"));

        // reliquary inscribe / import with replacement / --replace
        let e = p("reliquary inscribe peer pack version 1 replacement").unwrap();
        let f = p("registry inscribe peer pack --version 1 --replace").unwrap();
        assert_eq!(e, f);
        assert!(e.replace);

        let g = p("reliquary import ./pack.json key ed25519:abc replacement").unwrap();
        let h = p("registry import ./pack.json --key ed25519:abc --replace").unwrap();
        assert_eq!(g, h);
        assert!(g.replace);

        // registry publish RITUAL
        let i = p("registry publish my-ritual").unwrap();
        let j = p("reliquary publish my-ritual").unwrap();
        assert_eq!(i, j);
        assert_eq!(i.positionals, ["publish", "my-ritual"]);
    }

    #[test]
    fn allow_hold_pairs() {
        for (kw, fl, expected) in [
            (
                "grant inbox-triage from mail selecting move on folder=Inbox warded always",
                "allow inbox-triage --from mail --select move --on folder=Inbox --hold always",
                Some(crate::ritual::Floor::Always),
            ),
            (
                "grant inbox-triage from mail selecting move on folder=Inbox warded never",
                "allow inbox-triage --from mail --select move --on folder=Inbox --hold never",
                Some(crate::ritual::Floor::Never),
            ),
        ] {
            let a = p(kw).unwrap();
            let b = p(fl).unwrap();
            assert_eq!(a, b);
            assert_eq!(a.hold, expected);
        }
        let open_kw = p("grant r from file selecting write_text targets open").unwrap();
        let open_fl = p("allow r --from file --select write_text --targets open").unwrap();
        assert_eq!(open_kw, open_fl);
        assert_eq!(open_kw.open_targets, Some(true));
        let closed_kw = p("grant r from file selecting write_text targets closed").unwrap();
        let closed_fl = p("allow r --from file --select write_text --targets closed").unwrap();
        assert_eq!(closed_kw, closed_fl);
        assert_eq!(closed_kw.open_targets, Some(false));
    }

    #[test]
    fn allow_hold_rejects_unknown_value() {
        assert!(p("allow r --from file --select write_text --hold maybe").is_err());
        assert!(p("grant r from file selecting write_text warded model").is_err());
        assert!(p("allow r --from file --select write_text --targets maybe").is_err());
        assert!(p("run r --hold always").is_err());
    }
}
