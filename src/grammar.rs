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
    /// Base version (or `latest`) for `proposal submit FILE --revises VERSION` (`revising VERSION`).
    pub revises: Option<String>,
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
    /// Start date for `demo` Git history or `exhume` / `dataset export` window (`since DATE` / `--since DATE`).
    pub since: Option<String>,
    pub boundaries: bool,
    pub benchmark: bool,
    /// `self-install dev` / `--dev`: allow installing a dev build (dirty, untagged or off master).
    pub dev: bool,
    /// `self-install system` / `--system`: the root step, which writes only the canonical binary.
    pub system: bool,
    /// `bin-dir DIR` / `--bin-dir DIR`: where the one canonical `summonr` lives.
    pub bin_dir: Option<String>,
    /// `sha256 HEX` / `--sha256 HEX`: the hash the root step must find in the binary it installs.
    pub sha256: Option<String>,
    /// `self-install allow-downgrade` / `--allow-downgrade`: replace a newer installed binary.
    pub allow_downgrade: bool,
    /// `self-install force-unknown-schema` / `--force-unknown-schema`: install although a state database's schema cannot be read.
    pub force_unknown_schema: bool,
    pub argv: Vec<String>,
    pub dataset_ritual: Option<String>,
    pub dataset_until: Option<String>,
    pub dataset_outcome: Option<String>,
    pub fingerprints_only: bool,
    /// Export only verify-clean, leyline_claims == TRUE, S7-scrubbed R_core trajectories (`r-core` / `--r-core`).
    pub r_core: bool,
    /// Include an advisory petition-brief/1 explanation (`explaining` / `--explain`).
    pub explain: bool,
    pub simulate: bool,
    pub baseline: bool,
    /// An assay that performs its writes for real.
    pub live: bool,
    /// Only the outcome, result, usage and child runs (`brief` / `--brief`).
    pub brief: bool,
    /// Include full events, effects, inputs, and definitions (`full` / `--full`).
    pub full: bool,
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
    /// Output file or directory for `scry` / `view` (`out PATH` / `--out PATH`).
    pub out: Option<String>,
    pub schema: Option<String>,
    pub session: Option<String>,
    pub format: Option<String>,
    /// Org charter & operator/scope clauses.
    pub parent: Option<String>,
    pub scope: Option<String>,
    pub signing: Option<String>,
    pub custody: Option<String>,
    pub template: Option<String>,
    pub expires: Option<String>,
    pub seq: Option<u64>,
    /// With `scope show` (`charter show`): show effective chain-met scope.
    pub effective: bool,
    /// Maximum tool-call budget for `inquest` (`tribunal`).
    pub budget: Option<String>,
    /// Target cloister name for `apert open` (`window open`).
    pub cloister: Option<String>,
    /// Duration for `apert open` (`window open`), e.g. `30m`, `1h`.
    pub apert_for: Option<String>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelpGroup {
    Run,
    WriteRituals,
    Permissions,
    Records,
    Sessions,
    Testing,
    AgentsPeersPacts,
    Organisation,
    TheCore,
}

impl HelpGroup {
    pub const ALL: &'static [Self] = &[
        Self::Run,
        Self::WriteRituals,
        Self::Permissions,
        Self::Records,
        Self::Sessions,
        Self::Testing,
        Self::AgentsPeersPacts,
        Self::Organisation,
        Self::TheCore,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Run => "Run",
            Self::WriteRituals => "Write rituals",
            Self::Permissions => "Permissions and approvals",
            Self::Records => "Records and evidence",
            Self::Sessions => "Sessions",
            Self::Testing => "Testing and experiments",
            Self::AgentsPeersPacts => "Agents, peers and pacts",
            Self::Organisation => "Organisation",
            Self::TheCore => "The core",
        }
    }
}

/// Whether a verb takes a target operand in position 1, and what to call it
/// when a clause keyword appears before the required target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    None,
    Optional,
    Required(&'static str),
}

impl TargetKind {
    pub const fn takes_target(self) -> bool {
        !matches!(self, Self::None)
    }

    pub const fn required_label(self) -> Option<&'static str> {
        match self {
            Self::Required(label) => Some(label),
            Self::None | Self::Optional => None,
        }
    }
}

/// Positional arity for every canonical verb in `VERBS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arity {
    /// At most `n` positionals; anything past `n` is refused with this explanation.
    Max(usize, &'static str),
    /// Arity depends on a subcommand or on clauses that replace positionals.
    Contextual,
    /// Positional rules are enforced by the command's own dispatcher.
    Dispatcher,
}

/// Single declarative metadata record for one canonical command verb.
#[derive(Clone, Copy, Debug)]
pub struct VerbDef {
    pub ritual: &'static str,
    pub plain: &'static str,
    pub group: HelpGroup,
    pub target: TargetKind,
    pub arity: Arity,
    pub takes_clauses: bool,
    pub summary: &'static str,
}

impl VerbDef {
    const fn new(
        ritual: &'static str,
        plain: &'static str,
        group: HelpGroup,
        target: TargetKind,
        arity: Arity,
        summary: &'static str,
    ) -> Self {
        Self { ritual, plain, group, target, arity, takes_clauses: true, summary }
    }

    const fn no_clauses(mut self) -> Self {
        self.takes_clauses = false;
        self
    }
}

pub const VERBS: &[VerbDef] = &[
    VerbDef::new("validate", "compile", HelpGroup::WriteRituals, TargetKind::Required("a ritual name or file"), Arity::Max(1, "takes one ritual file"), "Check a ritual file offline and return its compiled contract"),
    VerbDef::new("invoke", "run", HelpGroup::Run, TargetKind::Required("a ritual name"), Arity::Max(1, "takes one ritual name or file"), "Execute a saved ritual or a ritual file"),
    VerbDef::new("rehearse", "", HelpGroup::Run, TargetKind::Required("a ritual name"), Arity::Max(1, "takes one ritual name or file"), "Validate and preview an invocation without executing it"),
    VerbDef::new("inscribe", "save", HelpGroup::WriteRituals, TargetKind::Required("a ritual name or file"), Arity::Max(1, "takes one ritual file, directory, or name"), "Save a ritual file (or live session) as a new versioned ritual"),
    VerbDef::new("efface", "unsave", HelpGroup::WriteRituals, TargetKind::Required("a ritual name"), Arity::Max(1, "takes one ritual name; add `version N` to remove one version"), "Remove a saved ritual, or one version of it; its runs stay in history"),
    VerbDef::new("summon", "session", HelpGroup::Sessions, TargetKind::Optional, Arity::Contextual, "Open an interactive summon session (or `list` / `close ID`)"),
    VerbDef::new("soul", "system", HelpGroup::Sessions, TargetKind::Required("a session ID"), Arity::Contextual, "Set or inspect the system prompt of a live summon session"),
    VerbDef::new("bind", "attach", HelpGroup::Sessions, TargetKind::Required("a session ID"), Arity::Contextual, "Attach a file or text binding to a live summon session"),
    VerbDef::new("imbue", "configure", HelpGroup::Sessions, TargetKind::Required("a session ID"), Arity::Max(1, "takes one session ID; use `at k=v` (`--set`) or `given requests=N` (`--arg`)"), "Set model settings or mana limits on a live summon session"),
    VerbDef::new("bid", "ask", HelpGroup::Sessions, TargetKind::Required("a session ID"), Arity::Contextual, "Send a bounded prompt turn to a live summon session"),
    VerbDef::new("lethe", "forget", HelpGroup::Sessions, TargetKind::Required("a session ID"), Arity::Contextual, "Trim or clear conversation turns from a live summon session"),
    VerbDef::new("sweep", "experiment", HelpGroup::Testing, TargetKind::Required("a ritual name"), Arity::Max(1, "takes one ritual name"), "Run a parameter sweep over models, settings, or cases"),
    VerbDef::new("judge", "score", HelpGroup::Testing, TargetKind::Required("an experiment ID"), Arity::Max(1, "takes one experiment ID"), "Score an experiment's trials against expected outputs or a touchstone"),
    VerbDef::new("weigh", "rank", HelpGroup::Testing, TargetKind::Required("an experiment ID"), Arity::Max(1, "takes one experiment ID"), "Rank variants in an experiment or compare two experiments"),
    VerbDef::new("fence", "reconcile", HelpGroup::Permissions, TargetKind::Optional, Arity::Max(2, "takes an action and at most one target"), "Review and resolve interrupted external writes"),
    VerbDef::new("grimoire", "rituals", HelpGroup::WriteRituals, TargetKind::None, Arity::Contextual, "List saved rituals; `read NAME` shows one"),
    VerbDef::new("grant", "allow", HelpGroup::Permissions, TargetKind::Required("a ritual name"), Arity::Contextual, "Give a ritual standing permission to use selected tools within a scope until revoked"),
    VerbDef::new("revoke", "disallow", HelpGroup::Permissions, TargetKind::Required("a ritual name"), Arity::Max(1, "takes one ritual name"), "Withdraw matching authority"),
    VerbDef::new("circle", "list", HelpGroup::Run, TargetKind::None, Arity::Max(0, "takes no positional arguments"), "List active summons").no_clauses(),
    VerbDef::new("job", "queue", HelpGroup::Run, TargetKind::None, Arity::Dispatcher, "Coordinate shared work and its results"),
    VerbDef::new("reliquary", "registry", HelpGroup::WriteRituals, TargetKind::None, Arity::Dispatcher, "Publish and install signed ritual packs"),
    VerbDef::new("rite", "workflow", HelpGroup::Run, TargetKind::None, Arity::Dispatcher, "Run multi-stage rites with gates and assumptions"),
    VerbDef::new("audit", "", HelpGroup::Records, TargetKind::None, Arity::Dispatcher, "Inspect or verify the tamper-evident administrative audit log"),
    VerbDef::new("operator", "", HelpGroup::Organisation, TargetKind::None, Arity::Dispatcher, "Manage operator keys and scope templates: new, add, list, revoke"),
    VerbDef::new("org", "", HelpGroup::Organisation, TargetKind::None, Arity::Dispatcher, "Signed org tree: init, charter, admit, activate, tree, show"),
    VerbDef::new("charter", "scope", HelpGroup::Organisation, TargetKind::None, Arity::Dispatcher, "Inspect or set a principal's scope: show PRINCIPAL [effective], set PRINCIPAL FILE"),
    VerbDef::new("owner", "", HelpGroup::Organisation, TargetKind::None, Arity::Dispatcher, "Manage the core owner key channel: key init [key K]"),
    VerbDef::new("await", "wait", HelpGroup::Run, TargetKind::Required("a summon ID"), Arity::Max(1, "takes one summon"), "Block until a summon ends"),
    VerbDef::new("banish", "stop", HelpGroup::Run, TargetKind::Required("a summon ID"), Arity::Contextual, "Request graceful termination of a summon"),
    VerbDef::new("revive", "resume", HelpGroup::Run, TargetKind::Required("a summon ID"), Arity::Max(1, "takes one summon"), "Resume an exhausted, cancelled, or interrupted summon from its last checkpoint"),
    VerbDef::new("recast", "", HelpGroup::Run, TargetKind::Required("a summon ID"), Arity::Max(2, "takes a run ID and a step ID"), "Branch from an earlier checkpoint of an ended summon: RUN STEP"),
    VerbDef::new("follow", "tail", HelpGroup::Run, TargetKind::Required("a summon ID"), Arity::Max(1, "takes one summon"), "Follow a summon's live events until it ends"),
    VerbDef::new("key", "", HelpGroup::AgentsPeersPacts, TargetKind::None, Arity::Dispatcher, "Manage keys: new FILE, init-root FILE, sign-grant ..."),
    VerbDef::new("demo", "", HelpGroup::Testing, TargetKind::None, Arity::Max(0, "takes no positional arguments"), "Draft release notes with a model or replay a recorded run offline"),
    VerbDef::new("exhume", "dataset", HelpGroup::Records, TargetKind::None, Arity::Max(1, "takes one output file"), "Export ended runs' model steps to a local JSONL dataset"),
    VerbDef::new("possess", "launch", HelpGroup::AgentsPeersPacts, TargetKind::Optional, Arity::Dispatcher, "Run an agent CLI as a familiar's mapped OS user, or list / end / check possessions"),
    VerbDef::new("graveyard", "history", HelpGroup::Records, TargetKind::None, Arity::Max(0, "takes no positional arguments; use `--children RUN` to list a run's children"), "List ended summons"),
    VerbDef::new("epitaph", "receipt", HelpGroup::Records, TargetKind::Required("a summon ID"), Arity::Contextual, "A run's signed epitaph: RUN, RUN reveal PART, or export FROM TO FILE"),
    VerbDef::new("chain", "", HelpGroup::Records, TargetKind::None, Arity::Max(1, "takes no arguments or `mark`"), "This core's epitaph chain: show the head, or `chain mark` to print a shareable mark"),
    VerbDef::new("witness", "", HelpGroup::AgentsPeersPacts, TargetKind::Optional, Arity::Dispatcher, "Witnessing: PEER to submit this chain, accept NAME key K, list, drop NAME, tsa URL"),
    VerbDef::new("presence", "", HelpGroup::AgentsPeersPacts, TargetKind::None, Arity::Dispatcher, "Manage hardware-key owner presence: enroll, status, remove, reset"),
    VerbDef::new("verify", "", HelpGroup::Records, TargetKind::Optional, Arity::Max(2, "takes at most a file and a chain mark"), "Check this chain, a chain mark, or an exported or revealed file"),
    VerbDef::new("listen", "serve-signed", HelpGroup::AgentsPeersPacts, TargetKind::None, Arity::Max(1, "takes one address"), "Accept signed requests from other devices: listen ADDRESS:PORT"),
    VerbDef::new("identity", "whoami", HelpGroup::AgentsPeersPacts, TargetKind::None, Arity::Max(0, "takes no positional arguments"), "Show this core's public key and fingerprint").no_clauses(),
    VerbDef::new("elegy", "record", HelpGroup::Records, TargetKind::Required("a summon ID"), Arity::Max(1, "takes one summon"), "Read one summon's complete record"),
    VerbDef::new("scry", "view", HelpGroup::Records, TargetKind::Optional, Arity::Max(1, "takes at most one summon ID (or omit with --out DIR --limit N for an ensemble)"), "Export a summon or run ensemble as scry-trace/1 JSON"),
    VerbDef::new("ledger", "logs", HelpGroup::Records, TargetKind::Required("a summon ID"), Arity::Max(1, "takes one summon"), "Read one summon's chronological events"),
    VerbDef::new("assay", "test", HelpGroup::Testing, TargetKind::Required("a ritual name"), Arity::Contextual, "Run an assay set; record a baseline or check drift"),
    VerbDef::new("drill", "cases", HelpGroup::Testing, TargetKind::Required("a ritual name"), Arity::Max(1, "takes one ritual name"), "Run scripted drill cases with optional input overrides for every case; writes are simulated"),
    VerbDef::new("attune", "probe", HelpGroup::Testing, TargetKind::Required("a <provider>/<model>"), Arity::Max(1, "takes one <provider>/<model>"), "Probe a model's declared provider capabilities"),
    VerbDef::new("satchel", "tools", HelpGroup::WriteRituals, TargetKind::Optional, Arity::Max(1, "takes at most one reagent or reagent.tool filter"), "List available reagents and their tools (with input/output schemas when filtered)"),
    VerbDef::new("familiar", "agent", HelpGroup::AgentsPeersPacts, TargetKind::None, Arity::Dispatcher, "Manage signing identities and their grants for rituals, pacts, and provider probes"),
    VerbDef::new("peer", "peers", HelpGroup::AgentsPeersPacts, TargetKind::None, Arity::Dispatcher, "Pinned remote cores: add NAME url URL key K, list, remove NAME"),
    VerbDef::new("pool", "pools", HelpGroup::Permissions, TargetKind::None, Arity::Max(2, "takes `list`, `draws`, or `kill <name>`"), "Spending pools from config.yaml: list, draws, and kill"),
    VerbDef::new("pact", "contract", HelpGroup::AgentsPeersPacts, TargetKind::None, Arity::Dispatcher, "Manage and call agent-to-agent contracts"),
    VerbDef::new("petition", "approval", HelpGroup::Permissions, TargetKind::None, Arity::Contextual, "Review held actions and requests for standing permission. Permit or deny by ID or all; emend (correct) to deny with the right answer"),
    VerbDef::new("offering", "proposal", HelpGroup::Permissions, TargetKind::None, Arity::Max(2, "commands act on one ID or FILE at a time"), "Submit and review proposed rituals: submit FILE [--revises VERSION], list, show ID, accept ID [--confirm], reject ID"),
    VerbDef::new("cantrip", "helper", HelpGroup::Permissions, TargetKind::None, Arity::Max(2, "cantrip takes at most 2 positional words"), "Pure zero-grant helpers: learn FILE, list, cast NAME, forget NAME"),
    VerbDef::new("temper", "select", HelpGroup::Permissions, TargetKind::Required("a candidate JSON file"), Arity::Max(1, "takes one candidate JSON file"), "Thymic selection gate: test a cantrip (zero-mana guard) candidate against banes (antigenic failure signatures), clean epitaphs, and scry pierce (proof | gilt); supports wane (auto-demotion to advisory)"),
    VerbDef::new("inquest", "tribunal", HelpGroup::Permissions, TargetKind::Required("a petition ID"), Arity::Max(1, "takes one petition ID"), "Bounded zero-mana tool-backed verification tribunal: surfaces writs (indexed prior owner rulings), gathers hash-pinned tallies, and strikes unpinned hearsay claims"),
    VerbDef::new("brace", "harden", HelpGroup::Permissions, TargetKind::Required("a fault JSON file"), Arity::Max(1, "takes one fault JSON file"), "Preemptive owner-approved hardening proposal for a rising-strain fault (precursor stress from 0-mana FOQA tremors / rolling strain): synthesizes an unactivated offering candidate routed through temper (proof | gilt)"),
    VerbDef::new("repute", "calibration", HelpGroup::Records, TargetKind::Required("a subject name"), Arity::Max(1, "takes one subject name"), "Inspect actuarial repute (signed-epitaph calibration score), earned stipend (<= owner hard ceiling), reliability bins, and forfeit / ward snap-back state (UNKNOWN / abstain carries zero wager)"),
    VerbDef::new("apert", "window", HelpGroup::Permissions, TargetKind::None, Arity::Max(1, "takes `open`, `close`, or `status`"), "Owner-opened change window for slow-clock inner cloisters (stability-tier code boundaries in .scry-wards.toml): open --cloister NAME [--for DUR], close (verifies every vow via scry pierce), status"),
    VerbDef::new("feint", "inoculate", HelpGroup::Testing, TargetKind::Optional, Arity::Max(1, "takes at most one foil JSON file"), "Bounded --simulate inoculation run executing AST-forged foil mutants (@foil sim=true) ahead of apert with zero live side effects; records missed blind spots as lapses"),
    VerbDef::new("whet", "sharpen", HelpGroup::Permissions, TargetKind::Required("a lapse ID"), Arity::Max(1, "takes one lapse ID"), "Inoculation sharpening pipeline: feeds a caught lapse into a synthetic bane routed through temper (proof | gilt) without auto-activating"),
    VerbDef::new("glean", "sample", HelpGroup::Testing, TargetKind::Required("a ritual name"), Arity::Max(2, "takes a ritual name and an optional count"), "Sample real runs of a ritual as unlabeled assay cases"),
    VerbDef::new("mcp", "", HelpGroup::AgentsPeersPacts, TargetKind::None, Arity::Contextual, "Serve rituals to other agents over MCP: `mcp` (stdio) or `mcp http ADDR`"),
    VerbDef::new("core", "", HelpGroup::TheCore, TargetKind::None, Arity::Max(1, "takes at most one action: status, stop, restart, or migrate"), "Run the core; `core status` checks it; `core stop` ends it; `core restart` reloads it; `core migrate` backs up and migrates the database with no core running").no_clauses(),
    VerbDef::new("doctor", "", HelpGroup::TheCore, TargetKind::None, Arity::Max(0, "takes no positional arguments"), "Find every installed summonr (PATH, systemd units, MCP client configs) and flag copies that differ; read-only"),
    VerbDef::new("self-install", "", HelpGroup::TheCore, TargetKind::None, Arity::Max(0, "takes no positional arguments"), "Install this binary as the one canonical summonr and link the other copies to it"),
    VerbDef::new("help", "", HelpGroup::TheCore, TargetKind::None, Arity::Max(1, "takes at most one command name"), "Show this help").no_clauses(),
    VerbDef::new("version", "", HelpGroup::TheCore, TargetKind::None, Arity::Max(0, "takes no positional arguments"), "Print the version").no_clauses(),
];

pub fn verb_def(canonical: &str) -> Option<&'static VerbDef> {
    VERBS.iter().find(|v| v.ritual == canonical)
}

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
    let arity = verb_def(verb)?.arity;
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
                    Some("show") => Some((2, format!("{typed} show takes one petition ID"))),
                    Some("explain") => Some((2, format!("{typed} explain takes one petition ID"))),
                    Some("list") | None => Some((1, format!("{typed} list takes no extra arguments"))),
                    Some(other) => Some((0, format!("unknown {typed} action `{other}`; use `{typed} list`, `show ID`, `explain ID`, `permit`, `deny`, or `emend`"))),
                },
                _ => unreachable!("no positional rule for {verb}"),
            }
        }
    }
}

/// What target a targeted verb requires in position 1, when a clause keyword
/// there is an error rather than an optional omitted target.
fn required_target_kind(verb: &str) -> Option<&'static str> {
    verb_def(verb).and_then(|v| v.target.required_label())
}

/// Command/subcommand scope where a clause spelling is recognized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClauseScope {
    Global,
    Verb(&'static str),
    Verbs(&'static [&'static str]),
    VerbSub(&'static str, &'static [&'static str]),
    VerbSubs(&'static [(&'static str, &'static [&'static str])]),
}

impl ClauseScope {
    const fn is_global(self) -> bool {
        matches!(self, Self::Global)
    }

    fn matches(self, verb: &str, sub: Option<&str>) -> bool {
        match self {
            Self::Global => true,
            Self::Verb(v) => verb == v,
            Self::Verbs(vs) => vs.contains(&verb),
            Self::VerbSub(v, subs) => verb == v && sub.is_some_and(|s| subs.contains(&s)),
            Self::VerbSubs(pairs) => pairs.iter().any(|(v, subs)| {
                verb == *v && (subs.is_empty() || sub.is_some_and(|s| subs.contains(&s)))
            }),
        }
    }
}

/// How a clause parses into and renders from `Op`.
#[derive(Clone, Copy)]
pub enum ClauseKind {
    Value {
        get: fn(&Op) -> &Option<String>,
        slot: fn(&mut Op) -> &mut Option<String>,
        example: &'static str,
        label: &'static str,
    },
    Bool {
        get: fn(&Op) -> bool,
        slot: fn(&mut Op) -> &mut bool,
        label: &'static str,
    },
    Map {
        get: fn(&Op) -> &BTreeMap<String, String>,
        slot: fn(&mut Op) -> &mut BTreeMap<String, String>,
        hint: &'static str,
    },
    Custom {
        takes_value: bool,
    },
}

/// Single declarative metadata record for one grammar clause.
#[derive(Clone, Copy)]
pub struct ClauseDef {
    /// Canonical clause ID stored in `Cur::clauses` for position tracking.
    pub id: &'static str,
    /// Single-token keyword spelling (`None` when flag-only or multi-word).
    pub keyword: Option<&'static str>,
    /// Flag name without the leading `--` (`None` when keyword-only).
    pub flag: Option<&'static str>,
    /// Command/subcommand scope where this clause is recognized.
    pub scope: ClauseScope,
    /// Parsing and rendering behavior.
    pub kind: ClauseKind,
    /// Keyword doc string for help output (empty for undocumented meta-flags).
    pub kw_doc: &'static str,
    /// Flag doc string for global help output (`help all`, `help --json`).
    pub flag_doc: &'static str,
    /// Override for per-command help (`help CMD`); falls back to `flag_doc`.
    pub help_flag_doc: Option<&'static str>,
    /// One-line meaning for help output (empty for undocumented meta-flags).
    pub meaning: &'static str,
}

impl ClauseDef {
    #[allow(clippy::too_many_arguments)]
    const fn value(
        id: &'static str,
        keyword: &'static str,
        flag: &'static str,
        scope: ClauseScope,
        get: fn(&Op) -> &Option<String>,
        slot: fn(&mut Op) -> &mut Option<String>,
        example: &'static str,
        label: &'static str,
        kw_doc: &'static str,
        flag_doc: &'static str,
        meaning: &'static str,
    ) -> Self {
        Self {
            id,
            keyword: Some(keyword),
            flag: Some(flag),
            scope,
            kind: ClauseKind::Value { get, slot, example, label },
            kw_doc,
            flag_doc,
            help_flag_doc: None,
            meaning,
        }
    }

    #[allow(clippy::too_many_arguments)]
    const fn bool_flag(
        id: &'static str,
        keyword: Option<&'static str>,
        flag: &'static str,
        scope: ClauseScope,
        get: fn(&Op) -> bool,
        slot: fn(&mut Op) -> &mut bool,
        label: &'static str,
        kw_doc: &'static str,
        flag_doc: &'static str,
        meaning: &'static str,
    ) -> Self {
        Self {
            id,
            keyword,
            flag: Some(flag),
            scope,
            kind: ClauseKind::Bool { get, slot, label },
            kw_doc,
            flag_doc,
            help_flag_doc: None,
            meaning,
        }
    }

    #[allow(clippy::too_many_arguments)]
    const fn map(
        id: &'static str,
        keyword: &'static str,
        flag: &'static str,
        get: fn(&Op) -> &BTreeMap<String, String>,
        slot: fn(&mut Op) -> &mut BTreeMap<String, String>,
        hint: &'static str,
        kw_doc: &'static str,
        flag_doc: &'static str,
        meaning: &'static str,
    ) -> Self {
        Self {
            id,
            keyword: Some(keyword),
            flag: Some(flag),
            scope: ClauseScope::Global,
            kind: ClauseKind::Map { get, slot, hint },
            kw_doc,
            flag_doc,
            help_flag_doc: None,
            meaning,
        }
    }

    #[allow(clippy::too_many_arguments)]
    const fn custom(
        id: &'static str,
        keyword: Option<&'static str>,
        flag: &'static str,
        scope: ClauseScope,
        takes_value: bool,
        kw_doc: &'static str,
        flag_doc: &'static str,
        meaning: &'static str,
    ) -> Self {
        Self {
            id,
            keyword,
            flag: Some(flag),
            scope,
            kind: ClauseKind::Custom { takes_value },
            kw_doc,
            flag_doc,
            help_flag_doc: None,
            meaning,
        }
    }

    const fn with_help_flag(mut self, doc: &'static str) -> Self {
        self.help_flag_doc = Some(doc);
        self
    }

    pub const fn help_flag_doc(&self) -> &'static str {
        match self.help_flag_doc {
            Some(doc) => doc,
            None => self.flag_doc,
        }
    }

    pub const fn is_documented(&self) -> bool {
        !self.meaning.is_empty()
    }

    const fn is_no_value_flag(&self) -> bool {
        matches!(
            self.kind,
            ClauseKind::Bool { .. } | ClauseKind::Custom { takes_value: false }
        )
    }

    const fn is_value_keyword(&self) -> bool {
        self.keyword.is_some() && !self.is_no_value_flag()
    }
}

pub const CLAUSE_DEFS: &[ClauseDef] = &[
    ClauseDef::value("through", "through", "model", ClauseScope::Global, |op| &op.model, |op| &mut op.model, "through ollama/model", "the model", "through M", "--model M", "Model override"),
    ClauseDef::value("through-id", "through", "through", ClauseScope::Verb("petition"), |op| &op.through, |op| &mut op.through, "through p-123", "the snapshot petition ID", "through ID", "--through ID", "Snapshot petition ID for `petition permit/deny all`"),
    ClauseDef::map("at", "at", "set", |op| &op.settings, |op| &mut op.settings, "at temperature=0.2", "at k=v ...", "--set k=v ...", "Runtime settings"),
    ClauseDef::map("given", "given", "arg", |op| &op.args, |op| &mut op.args, "given count=100", "given k=v ...", "--arg k=v ...", "Typed ritual inputs"),
    ClauseDef::map("reading", "reading", "arg-file", |op| &op.arg_files, |op| &mut op.arg_files, "reading gold=./gold.json", "reading k=PATH ...", "--arg-file k=PATH ...", "Ritual inputs whose values are a file's text (at most 1 MiB)"),
    ClauseDef::value("as", "as", "name", ClauseScope::Global, |op| &op.name, |op| &mut op.name, "as inbox-rite", "the name", "as NAME", "--name NAME", "Assign a name"),
    ClauseDef::custom("json", Some("returning"), "json", ClauseScope::Global, false, "returning json", "--json", "Respond at acceptance as a JSON envelope"),
    ClauseDef::custom("wait", Some("then"), "wait", ClauseScope::Global, false, "then return [json]", "--wait [--json]", "Wait for completion"),
    ClauseDef::value("within", "within", "timeout", ClauseScope::Global, |op| &op.timeout, |op| &mut op.timeout, "within 5m", "the wait timeout", "within 5m", "--timeout 5m", "Bound the wait, not the work"),
    ClauseDef::custom("from", Some("from"), "from", ClauseScope::Global, true, "from R", "--from R", "Open a reagent scope"),
    ClauseDef::custom("selecting", Some("selecting"), "select", ClauseScope::Global, true, "selecting a b", "--select a,b", "Select tools in the open scope"),
    ClauseDef::custom("all", Some("all"), "all", ClauseScope::Global, false, "all", "--all", "Select every tool in scope or show full fence history"),
    ClauseDef::bool_flag("pending", Some("pending"), "pending", ClauseScope::Verb("fence"), |op| op.pending_fences, |op| &mut op.pending_fences, "pending", "pending", "--pending", "With fence list: show only fences that need attention"),
    ClauseDef::map("on", "on", "on", |op| &op.on, |op| &mut op.on, "on folder=Inbox", "on k=v", "--on k=v", "Resource scope of a permission"),
    ClauseDef::custom("under", None, "under", ClauseScope::Global, true, "on under=DIR", "--under DIR", "File or sight roots anywhere beneath DIR"),
    ClauseDef::map("into", "into", "into", |op| &op.into, |op| &mut op.into, "into folder=Receipts", "into k=v", "--into k=v", "Destination scope of a permission"),
    ClauseDef::custom("version", Some("version"), "version", ClauseScope::Global, true, "version N", "--version N", "Pin the preceding target or reagent"),
    ClauseDef::bool_flag("replacement", Some("replacement"), "replace", ClauseScope::Global, |op| op.replace, |op| &mut op.replace, "replacement", "replacement", "--replace", "Explicitly replace the named target"),
    ClauseDef::bool_flag("confirm", Some("confirm"), "confirm", ClauseScope::Verbs(&["grant", "offering", "inscribe"]), |op| op.confirm, |op| &mut op.confirm, "confirm", "confirm", "--confirm", "Confirm suspended grants (or auto-confirm unchanged authority on save --replace)"),
    ClauseDef {
        id: "confirmed",
        keyword: Some("confirmed"),
        flag: None,
        scope: ClauseScope::VerbSub("offering", &["accept"]),
        kind: ClauseKind::Custom { takes_value: false },
        kw_doc: "confirmed",
        flag_doc: "--confirm",
        help_flag_doc: None,
        meaning: "",
    },
    ClauseDef::value("revising", "revising", "revises", ClauseScope::VerbSub("offering", &["submit"]), |op| &op.revises, |op| &mut op.revises, "revising 1", "the base version", "revising VERSION", "--revises VERSION", "Revise an existing saved ritual version (version number or `latest`)"),
    ClauseDef::bool_flag("diff", Some("diff"), "diff", ClauseScope::Verb("grant"), |op| op.diff, |op| &mut op.diff, "diff", "diff", "--diff", "Show the full definition diff on grant confirmation even when long"),
    ClauseDef::value("hash", "hash", "hash", ClauseScope::Verb("grant"), |op| &op.expected_hash, |op| &mut op.expected_hash, "hash H", "the ritual hash", "hash H", "--hash H", "Require the reviewed ritual hash when granting authority"),
    ClauseDef::value("ritual", "ritual", "ritual", ClauseScope::Verb("exhume"), |op| &op.dataset_ritual, |op| &mut op.dataset_ritual, "ritual NAME / until DATE / outcome STATE", "ritual", "ritual NAME", "--ritual NAME", "Export runs of this ritual"),
    ClauseDef::value("since", "since", "since", ClauseScope::Verbs(&["demo", "exhume"]), |op| &op.since, |op| &mut op.since, "since DATE", "the start date", "since DATE", "--since DATE", "Start of the Git history or dataset window"),
    ClauseDef::value("until", "until", "until", ClauseScope::Verb("exhume"), |op| &op.dataset_until, |op| &mut op.dataset_until, "ritual NAME / until DATE / outcome STATE", "until", "until DATE", "--until DATE", "Include runs ended through this UTC date"),
    ClauseDef::value("outcome", "outcome", "outcome", ClauseScope::Verb("exhume"), |op| &op.dataset_outcome, |op| &mut op.dataset_outcome, "ritual NAME / until DATE / outcome STATE", "outcome", "outcome STATE", "--outcome STATE", "Export runs with this outcome"),
    ClauseDef::bool_flag("fingerprints-only", Some("fingerprints-only"), "fingerprints-only", ClauseScope::Verb("exhume"), |op| op.fingerprints_only, |op| &mut op.fingerprints_only, "fingerprints-only", "fingerprints-only", "--fingerprints-only", "Replace each recorded request and response with a SHA-256 digest"),
    ClauseDef::bool_flag("r-core", Some("r-core"), "r-core", ClauseScope::Verb("exhume"), |op| op.r_core, |op| &mut op.r_core, "r-core", "r-core", "--r-core", "Export only verify-clean, leyline_claims == TRUE, S7-scrubbed R_core trajectories"),
    ClauseDef::bool_flag("explaining", Some("explaining"), "explain", ClauseScope::Verb("petition"), |op| op.explain, |op| &mut op.explain, "explaining", "explaining", "--explain", "Include an advisory-only petition-brief/1 explanation"),
    ClauseDef::bool_flag("yes", Some("yes"), "yes", ClauseScope::Verb("demo"), |op| op.yes, |op| &mut op.yes, "yes", "yes", "--yes", "Approve the held demo write without prompting"),
    ClauseDef::value("repo", "repo", "repo", ClauseScope::Verbs(&["demo", "temper", "inquest", "brace", "apert", "whet", "self-install"]), |op| &op.demo_repo, |op| &mut op.demo_repo, "repo PATH", "the repository path", "repo PATH", "--repo PATH", "Repository path for demo, temper, inquest, brace, apert, whet, or self-install (the checkout the binary was built from)"),
    ClauseDef::bool_flag("dev", Some("dev"), "dev", ClauseScope::Verb("self-install"), |op| op.dev, |op| &mut op.dev, "dev", "dev", "--dev", "Allow installing a dev build (dirty, untagged or off master); its version says dev"),
    ClauseDef::bool_flag("system", Some("system"), "system", ClauseScope::Verb("self-install"), |op| op.system, |op| &mut op.system, "system", "system", "--system", "The root step: write only the canonical binary, after checking its hash"),
    ClauseDef::value("bin-dir", "bin-dir", "bin-dir", ClauseScope::Verbs(&["self-install", "doctor"]), |op| &op.bin_dir, |op| &mut op.bin_dir, "bin-dir /usr/local/bin", "the directory", "bin-dir DIR", "--bin-dir DIR", "Directory of the one canonical summonr (default /usr/local/bin)"),
    ClauseDef::bool_flag("allow-downgrade", Some("allow-downgrade"), "allow-downgrade", ClauseScope::Verb("self-install"), |op| op.allow_downgrade, |op| &mut op.allow_downgrade, "allow-downgrade", "allow-downgrade", "--allow-downgrade", "Replace an installed binary of a newer version"),
    ClauseDef::bool_flag("force-unknown-schema", Some("force-unknown-schema"), "force-unknown-schema", ClauseScope::Verb("self-install"), |op| op.force_unknown_schema, |op| &mut op.force_unknown_schema, "force-unknown-schema", "force-unknown-schema", "--force-unknown-schema", "Install although a state database's schema cannot be read (you know it is not newer)"),
    ClauseDef::value("sha256", "sha256", "sha256", ClauseScope::Verb("self-install"), |op| &op.sha256, |op| &mut op.sha256, "sha256 HEX", "the expected SHA-256", "sha256 HEX", "--sha256 HEX", "The SHA-256 the root step must find in the binary it installs"),
    ClauseDef::bool_flag("boundaries", Some("boundaries"), "boundaries", ClauseScope::Verb("demo"), |op| op.boundaries, |op| &mut op.boundaries, "boundaries", "boundaries", "--boundaries", "Run the prompt injection and budget demo"),
    ClauseDef::bool_flag("benchmark", Some("benchmark"), "benchmark", ClauseScope::Verb("demo"), |op| op.benchmark, |op| &mut op.benchmark, "benchmark", "benchmark", "--benchmark", "Run the 5-question TAT-QA arithmetic benchmark live with your model"),
    ClauseDef::bool_flag("unbound", Some("unbound"), "unbound", ClauseScope::VerbSub("petition", &["permit"]), |op| op.unbound, |op| &mut op.unbound, "unbound", "unbound", "--unbound", "Explicitly permit a legacy petition with no recorded target binding"),
    ClauseDef::value("against", "against", "against", ClauseScope::Global, |op| &op.against, |op| &mut op.against, "against ./set.yaml", "the assay set", "against SET", "--against SET", "Assay set or drill file to run"),
    ClauseDef::value("recording", "recording", "record", ClauseScope::Global, |op| &op.record, |op| &mut op.record, "recording ./c.json", "the cassette path", "recording PATH", "--record PATH", "Record model and tool traffic to a cassette"),
    ClauseDef::bool_flag("simulating", Some("simulating"), "simulate", ClauseScope::Global, |op| op.simulate, |op| &mut op.simulate, "simulation", "simulating", "--simulate", "Answer writes with what they would do, changing nothing"),
    ClauseDef::bool_flag("brief", Some("brief"), "brief", ClauseScope::Global, |op| op.brief, |op| &mut op.brief, "brief", "brief", "--brief", "Show only outcome, result, usage and child runs (always fits one reply)"),
    ClauseDef::bool_flag("full", Some("full"), "full", ClauseScope::Global, |op| op.full, |op| &mut op.full, "full", "full", "--full", "Include full events, effects, inputs, and definitions in output"),
    ClauseDef::bool_flag("tethered", Some("tethered"), "cancel-on-drop", ClauseScope::Global, |op| op.cancel_on_drop, |op| &mut op.cancel_on_drop, "tethered", "tethered", "--cancel-on-drop", "With run --wait: cancel the summon if this client is killed or stops waiting"),
    ClauseDef::value("key", "key", "key", ClauseScope::Global, |op| &op.key, |op| &mut op.key, "key ed25519:…", "the key", "key K", "--key K", "A public key (ed25519:…) for familiar add or peer add"),
    ClauseDef::value("presence", "presence", "presence", ClauseScope::Global, |op| &op.presence, |op| &mut op.presence, "presence ~/.ssh/id_ed25519_sk", "the presence key", "presence PATH", "--presence PATH", "Hardware-backed OpenSSH key for owner-presence-gated acts"),
    ClauseDef::value("url", "url", "url", ClauseScope::Global, |op| &op.url, |op| &mut op.url, "url http://host:port", "the URL", "url U", "--url U", "A peer core's URL for peer add"),
    ClauseDef::value("pact", "pact", "pact", ClauseScope::Global, |op| &op.pact, |op| &mut op.pact, "pact order-parts", "the pact", "pact P", "--pact P", "With familiar allow: a pact the familiar may call under"),
    ClauseDef::custom("warded", Some("warded"), "hold", ClauseScope::Verb("grant"), true, "warded FLOOR", "--hold FLOOR", "With allow: approval floor for writes (always, model, or never)"),
    ClauseDef::custom("targets", Some("targets"), "targets", ClauseScope::Verb("grant"), true, "targets MODE", "--targets MODE", "With allow: allow model-chosen write targets (open or closed)"),
    ClauseDef::value("attuning", "attuning", "attune", ClauseScope::Global, |op| &op.attune, |op| &mut op.attune, "attuning PROVIDER", "the attunement provider", "attuning PROVIDER", "--attune PROVIDER", "With familiar allow or withdraw: a provider the familiar may probe"),
    ClauseDef::value("because", "because", "reason", ClauseScope::Global, |op| &op.reason, |op| &mut op.reason, "because \"the reason\"", "the reason", "because TEXT", "--reason TEXT", "With pact decline, reject or end: the reason"),
    ClauseDef::value("tsa-ca", "tsa-ca", "tsa-ca", ClauseScope::Global, |op| &op.tsa_ca, |op| &mut op.tsa_ca, "tsa-ca ./ca.pem", "the timestamp CA file", "tsa-ca F", "--tsa-ca F", "With verify: check RFC 3161 timestamps against this CA certificate"),
    ClauseDef::value("via", "via", "via", ClauseScope::Global, |op| &op.via, |op| &mut op.via, "via lab", "the peer", "via PEER", "--via PEER", "With mcp: reach this pinned peer core instead of this device's"),
    ClauseDef::value("socket", "socket", "socket", ClauseScope::Global, |op| &op.socket, |op| &mut op.socket, "socket /run/summonr-agents/agent.sock", "the agent socket path", "socket PATH", "--socket PATH", "With mcp: connect to an owner's agent.sock (Linux SO_PEERCRED familiar boundary)"),
    ClauseDef::value("children", "children", "children", ClauseScope::Global, |op| &op.children, |op| &mut op.children, "children s-1234", "the parent run", "children RUN", "--children RUN", "With history: list a run's child summons, ended or not"),
    ClauseDef::bool_flag("recursive", Some("recursive"), "recursive", ClauseScope::Global, |op| op.recursive, |op| &mut op.recursive, "recursive", "recursive", "--recursive", "With history children: the whole tree of descendants, with requests and tokens"),
    ClauseDef::custom("limit", Some("limit"), "limit", ClauseScope::Verbs(&["graveyard", "scry"]), true, "limit N", "--limit N", "With history or scry: how many ended summons, 1 to 1000"),
    ClauseDef::value("out", "out", "out", ClauseScope::Verb("scry"), |op| &op.out, |op| &mut op.out, "out ./trace.json", "the output path", "out PATH", "--out PATH", "With scry: write scry-trace/1 JSON to this file (or directory for ensembles)"),
    ClauseDef::value("before", "before", "before", ClauseScope::Verb("graveyard"), |op| &op.before, |op| &mut op.before, "before s-1234", "the cursor summon", "before ID", "--before ID", "With history: only summons that ended before this one"),
    ClauseDef::bool_flag("baseline", Some("baseline"), "baseline", ClauseScope::Global, |op| op.baseline, |op| &mut op.baseline, "baseline", "baseline", "--baseline", "Record the account as the baseline"),
    ClauseDef::bool_flag("live", Some("live"), "live", ClauseScope::Global, |op| op.live, |op| &mut op.live, "live mode", "live", "--live", "Let an assay perform its writes instead of simulating them"),
    ClauseDef::value("replaying", "replaying", "replay", ClauseScope::Global, |op| &op.replay, |op| &mut op.replay, "replaying ./c.json", "the cassette path", "replaying PATH", "--replay PATH", "Replay a cassette offline instead of calling models and tools"),
    ClauseDef::bool_flag("strict", Some("strict"), "strict", ClauseScope::Verbs(&["invoke", "rehearse"]), |op| op.strict, |op| &mut op.strict, "strict", "strict", "--strict", "Fail a replay as drifted (exit 12) if recorded entries go unused"),
    ClauseDef::bool_flag("dry-run", None, "dry-run", ClauseScope::Global, |op| op.dry_run, |op| &mut op.dry_run, "dry-run", "rehearse R", "run R --dry-run", "Preview without executing").with_help_flag("--dry-run"),
    ClauseDef::value("file", "file", "file", ClauseScope::Global, |op| &op.file, |op| &mut op.file, "file ./notes.txt", "the file path", "file PATH", "--file PATH", "Input file for bind, soul, or inscribe"),
    ClauseDef::value("schema", "schema", "schema", ClauseScope::Global, |op| &op.schema, |op| &mut op.schema, "schema '{\"type\":\"object\"}'", "the schema", "schema JSON", "--schema JSON", "Output JSON schema for bid"),
    ClauseDef::value("session", "session", "session", ClauseScope::Global, |op| &op.session, |op| &mut op.session, "session m-1234", "the session ID", "session ID", "--session ID", "Live summon session ID for inscribe"),
    ClauseDef::bool_flag("check-all", None, "check-all", ClauseScope::Verb("inscribe"), |op| op.check_all, |op| &mut op.check_all, "check all", "check all", "--check-all", "Validate every saved ritual version without changing it"),
    ClauseDef::value("format", "format", "format", ClauseScope::Global, |op| &op.format, |op| &mut op.format, "--format json", "the output format", "format FMT", "--format FMT", "Output format (json or ndjson) for audit export"),
    ClauseDef::value("to", "to", "task", ClauseScope::Global, |op| &op.task, |op| &mut op.task, "to \"task text\"", "the task", "to TASK", "--task TASK", "Prompt or task text for an interactive bid"),
    ClauseDef::value("parent", "parent", "parent", ClauseScope::VerbSubs(&[("org", &["charter"]), ("operator", &["new", "add"])]), |op| &op.parent, |op| &mut op.parent, "parent root", "the parent", "parent P", "--parent P", "With org charter or operator new/add: parent principal name or `root`"),
    ClauseDef::value("scope", "scope", "scope", ClauseScope::VerbSub("org", &["charter"]), |op| &op.scope, |op| &mut op.scope, "scope scope.json", "the scope file", "scope FILE", "--scope FILE", "With org charter: JSON/YAML scope file"),
    ClauseDef::value("signing", "signing", "signing", ClauseScope::VerbSub("org", &["charter"]), |op| &op.signing, |op| &mut op.signing, "signing root.key", "the signing key file", "signing KEYFILE", "--signing KEYFILE", "With org charter: parent or root private key file"),
    ClauseDef::value("custody", "custody", "custody", ClauseScope::VerbSub("org", &["charter"]), |op| &op.custody, |op| &mut op.custody, "custody device", "the custody", "custody C", "--custody C", "With org charter: key custody (device, token, hosted)"),
    ClauseDef::value("template", "template", "template", ClauseScope::VerbSubs(&[("org", &["charter"]), ("operator", &["new", "add"])]), |op| &op.template, |op| &mut op.template, "template admin", "the template", "template T", "--template T", "With org charter or operator new/add: scope template"),
    ClauseDef::value("expires", "expires", "expires", ClauseScope::VerbSub("org", &["charter"]), |op| &op.expires, |op| &mut op.expires, "expires 30d", "the expiry duration", "expires DUR", "--expires DUR", "With org charter: charter lifetime duration (e.g. 30d)"),
    ClauseDef::custom("seq", Some("seq"), "seq", ClauseScope::VerbSub("org", &["charter"]), true, "seq N", "--seq N", "With org charter: charter sequence number (default 1)"),
    ClauseDef::bool_flag("effective", Some("effective"), "effective", ClauseScope::VerbSub("charter", &["show"]), |op| op.effective, |op| &mut op.effective, "effective", "effective", "--effective", "With scope show (charter show): show effective chain-met scope"),
    ClauseDef::value("budget", "budget", "budget", ClauseScope::Verb("inquest"), |op| &op.budget, |op| &mut op.budget, "budget 4", "the tool-call budget", "budget N", "--budget N", "With inquest (bounded zero-mana verification tribunal): max read-only tool calls (1..=8)"),
    ClauseDef::value("cloister", "cloister", "cloister", ClauseScope::VerbSub("apert", &["open"]), |op| &op.cloister, |op| &mut op.cloister, "cloister inner-authority", "the cloister name", "cloister NAME", "--cloister NAME", "With apert open: stability-tier cloister boundary to open"),
    ClauseDef::value("for", "for", "for", ClauseScope::VerbSub("apert", &["open"]), |op| &op.apert_for, |op| &mut op.apert_for, "for 30m", "the window duration", "for DUR", "--for DUR", "With apert open: duration before the apert window expires fail-closed (default 1h)"),
    ClauseDef::bool_flag("help", None, "help", ClauseScope::Global, |op| op.help, |op| &mut op.help, "help", "", "", ""),
];

/// A value-taking keyword in position 1 followed immediately by a non-meta
/// `--flag` (such as `invoke through --arg x=1`) cannot be a clause and is
/// unambiguously a flag-escaped target name.
fn is_flag_escaped_target(tok: &str, next: Option<&str>) -> bool {
    let is_value_kw = CLAUSE_DEFS
        .iter()
        .any(|c| c.scope.is_global() && c.keyword == Some(tok) && c.is_value_keyword());
    is_value_kw
        && matches!(
            next,
            Some(n) if n.starts_with("--") && !matches!(n, "--json" | "--help")
        )
}

fn find_flag(verb: &str, sub: Option<&str>, name: &str) -> Option<&'static ClauseDef> {
    CLAUSE_DEFS
        .iter()
        .find(|c| !c.scope.is_global() && c.scope.matches(verb, sub) && c.flag == Some(name))
        .or_else(|| {
            CLAUSE_DEFS
                .iter()
                .find(|c| c.scope.is_global() && c.flag == Some(name))
        })
}

fn find_keyword(verb: &str, sub: Option<&str>, tok: &str) -> Option<&'static ClauseDef> {
    CLAUSE_DEFS
        .iter()
        .find(|c| !c.scope.is_global() && c.scope.matches(verb, sub) && c.keyword == Some(tok))
        .or_else(|| {
            CLAUSE_DEFS
                .iter()
                .find(|c| c.scope.is_global() && c.keyword == Some(tok))
        })
}

fn clause_by_id(id: &str) -> &'static ClauseDef {
    CLAUSE_DEFS
        .iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| unreachable!("missing clause `{id}` in CLAUSE_DEFS"))
}

pub fn canonical_verb(word: &str) -> Option<&'static str> {
    VERBS
        .iter()
        .find(|v| v.ritual == word || (!v.plain.is_empty() && v.plain == word))
        .map(|v| v.ritual)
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
    let verb_candidates = VERBS.iter().flat_map(|v| {
        std::iter::once(v.ritual).chain((!v.plain.is_empty()).then_some(v.plain))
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

fn suggest_flag(verb: &str, sub: Option<&str>, name: &str) -> Option<&'static str> {
    let scoped = CLAUSE_DEFS
        .iter()
        .filter(|c| !c.scope.is_global() && c.scope.matches(verb, sub))
        .filter_map(|c| c.flag);
    let global = CLAUSE_DEFS
        .iter()
        .filter(|c| c.scope.is_global())
        .filter_map(|c| c.flag);
    crate::util::did_you_mean(name, scoped.chain(global))
}

fn suggest_keyword(verb: &str, sub: Option<&str>, name: &str) -> Option<&'static str> {
    let scoped = CLAUSE_DEFS
        .iter()
        .filter(|c| !c.scope.is_global() && c.scope.matches(verb, sub))
        .filter_map(|c| c.keyword);
    let global = CLAUSE_DEFS
        .iter()
        .filter(|c| c.scope.is_global())
        .filter_map(|c| c.keyword);
    crate::util::did_you_mean(name, scoped.chain(global))
}

fn plain_verb(canonical: &str) -> &str {
    verb_def(canonical)
        .filter(|v| !v.plain.is_empty())
        .map(|v| v.plain)
        .unwrap_or(canonical)
}

fn takes_target(canonical: &str) -> bool {
    verb_def(canonical).is_some_and(|v| v.target.takes_target())
}

struct Cur<'a> {
    a: &'a [String],
    i: usize,
    verb: &'static str,
    clauses: BTreeMap<&'static str, usize>,
}

impl<'a> Cur<'a> {
    fn subcommand(&self) -> Option<&str> {
        self.a.get(1).map(String::as_str)
    }

    fn is_ritual_check(&self, tok: &str, pos: usize) -> bool {
        self.verb == "inscribe" && tok == "check" && self.a.get(pos + 1).is_some_and(|next| next == "all")
    }

    fn is_keyword(&self, tok: &str, pos: usize) -> bool {
        if self.verb == "owner" && pos == 1 && tok == "key" {
            return false;
        }
        if self.is_ritual_check(tok, pos)
            || CLAUSE_DEFS
                .iter()
                .any(|c| c.scope.is_global() && c.keyword == Some(tok))
        {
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
        !name_operand
            && CLAUSE_DEFS.iter().any(|c| {
                !c.scope.is_global()
                    && c.scope.matches(self.verb, self.subcommand())
                    && c.keyword == Some(tok)
            })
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

    fn reject_clauses_outside(
        &self,
        allowed_clauses: &[&str],
        msg: &str,
        hint: &str,
    ) -> Result<(), ParseError> {
        if let Some(index) = self
            .clauses
            .iter()
            .filter(|(name, _)| !allowed_clauses.contains(name))
            .map(|(_, index)| *index)
            .min()
        {
            return Err(self.err(index, msg, hint));
        }
        Ok(())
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

/// Detect whether raw CLI arguments request JSON output (`--json`,
/// `returning json`, or `then return json`) before full grammar parsing.
pub fn json_requested(args: &[String]) -> bool {
    args.iter().any(|a| a == "--json")
        || has_returning_json(args)
        || args
            .windows(3)
            .any(|w| w[0] == "then" && w[1] == "return" && w[2] == "json")
}

fn has_returning_json(args: &[String]) -> bool {
    args.windows(2).any(|w| w[0] == "returning" && w[1] == "json")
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
    let mut returning_seen = has_returning_json(before);
    if json_requested(before) {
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
    if op.timeout.is_some()
        && !op.wait
        && !matches!(op.verb.as_str(), "await" | "petition" | "inquest" | "feint")
    {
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
    if verb == "grant"
        && op.positionals.first().is_some_and(|s| s == "list")
        && op.scopes.is_empty()
        && !op.confirm
    {
        cur.reject_clauses_outside(
            &["json", "returning"],
            "allow list takes only an optional ritual name and JSON output",
            "allow list [RITUAL] [--json]",
        )?;
    }
    if op.confirm {
        if verb == "offering" {
            let msg = "confirm/confirmed is valid only with proposal accept ID [--confirm]";
            let hint = "proposal accept ID --confirm";
            if op.positionals.first().is_none_or(|s| s != "accept") {
                return Err(cur.err(cur.clause_index("confirmed"), msg, hint));
            }
            cur.reject_clauses_outside(
                &["json", "returning", "confirmed", "confirm", "presence"],
                msg,
                hint,
            )?;
        } else if verb == "inscribe" {
            let msg = "confirm on save/inscribe requires --replace";
            let hint = "save FILE --replace --confirm";
            if !op.replace {
                return Err(cur.err(cur.clause_index("confirm"), msg, hint));
            }
            cur.reject_clauses_outside(
                &["json", "returning", "confirm", "replacement", "name", "file", "session"],
                msg,
                hint,
            )?;
        } else {
            let msg = "confirm takes the ritual name, optional grant scopes, optional hash, diff, and JSON output";
            let hint = "allow RITUAL --confirm [--hash H] [--diff]";
            if verb != "grant" || op.version.is_some() {
                return Err(cur.err(cur.clause_index("confirm"), msg, hint));
            }
            cur.reject_clauses_outside(
                &[
                    "json", "returning", "confirm", "warded", "targets", "diff", "hash",
                    "presence", "from", "selecting", "all", "version", "on", "under", "into",
                ],
                msg,
                hint,
            )?;
        }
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
            let takes_clauses = verb_def(verb).is_some_and(|v| v.takes_clauses);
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
    if verb == "org" {
        let sub = op.positionals.first().map(String::as_str);
        if op.key.is_some() && !matches!(sub, Some("init" | "charter")) {
            return Err(cur.err(cur.clause_index("key"), "key is valid only with org init or org charter", ""));
        }
        match sub {
            Some("init") if op.key.is_none() => {
                return Err(cur.err(last, "`org init` requires `key ed25519:...` (`--key`)", ""));
            }
            Some("charter") => {
                if op.scope.is_some() && op.template.is_some() {
                    return Err(cur.err(
                        last,
                        "`scope` and `template` cannot both be given",
                        "use either `scope FILE` or `template T`",
                    ));
                }
                for (missing, msg) in [
                    (op.key.is_none(), "`org charter` requires `key ed25519:...` (`--key`)"),
                    (op.parent.is_none(), "`org charter` requires `parent P` (`--parent`)"),
                    (
                        op.scope.is_none() && op.template.is_none(),
                        "`org charter` requires either `scope FILE` (`--scope`) or `template T` (`--template`)",
                    ),
                    (op.custody.is_none(), "`org charter` requires `custody device|token|hosted` (`--custody`)"),
                    (op.signing.is_none(), "`org charter` requires `signing KEYFILE` (`--signing`)"),
                ] {
                    if missing {
                        return Err(cur.err(last, msg, ""));
                    }
                }
            }
            _ => {}
        }
    }
    if op.effective && !(verb == "charter" && op.positionals.first().map(String::as_str) == Some("show")) {
        return Err(cur.err(
            cur.clause_index("effective"),
            "`effective` is valid only with `scope show` (`charter show`)",
            "scope show PRINCIPAL --effective",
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
        cur.reject_clauses_outside(
            &["json", "returning"],
            "attune accepts only the JSON output clause",
            "probe PROVIDER/MODEL --json",
        )?;
    }
    if op.check_all {
        let msg = "check all takes only the JSON output clause";
        let hint = "inscribe --check-all [--json]";
        if verb != "inscribe" || !op.positionals.is_empty() {
            return Err(cur.err(cur.clause_index("check-all"), msg, hint));
        }
        cur.reject_clauses_outside(&["json", "returning", "check-all"], msg, hint)?;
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
        ("simulating", matches!(verb, "invoke" | "feint"), "simulating is valid only with invoke or feint"),
        ("tsa-ca", verb == "verify", "tsa-ca is valid only with verify"),
        ("key", matches!(verb, "familiar" | "peer" | "verify" | "witness" | "pact" | "audit" | "operator" | "reliquary" | "org" | "presence" | "owner"),
            "key is valid only with familiar, peer, verify, witness, pact, audit, operator, reliquary, org, presence, or owner"),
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
        "boundaries" => op.benchmark || op.demo_repo.is_some() || op.since.is_some(),
        "benchmark" => op.boundaries || op.demo_repo.is_some() || op.since.is_some(),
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
        if tok == "--" {
            while let Some(rest) = cur.next() {
                op.positionals.push(rest.to_string());
            }
            break;
        }
        let (name, attached, is_flag) = if let Some(rest) = tok.strip_prefix("--") {
            match rest.split_once('=') {
                Some((n, v)) => (n, Some(v), true),
                None => (rest, None, true),
            }
        } else {
            (tok, None, false)
        };
        let def = if is_flag {
            if name == "essence" {
                return Err(cur.err(
                    pos,
                    "use `mana:` in ritual definitions or pass session limits with `given` / `--arg`",
                    "mana: {requests: 2} or --arg requests=2",
                ));
            }
            let Some(def) = find_flag(cur.verb, cur.subcommand(), name) else {
                let typed = typed_verb(cur, cur.verb);
                let hint = format!("summonr help {typed}");
                let msg = match suggest_flag(cur.verb, cur.subcommand(), name) {
                    Some(cand) => format!("`{tok}` isn't a clause of `{typed}` (did you mean `--{cand}`?)"),
                    None => format!("`{tok}` isn't a clause of `{typed}`; run `summonr help {typed}` to list its clauses"),
                };
                return Err(cur.err(pos, msg, hint));
            };
            if def.is_no_value_flag() && attached.is_some() {
                return Err(cur.err(
                    pos,
                    format!("flag `--{name}` does not take a value"),
                    format!("--{name}"),
                ));
            }
            def
        } else if tok == "-h" {
            clause_by_id("help")
        } else if cur.is_ritual_check(name, pos) {
            cur.next();
            clause_by_id("check-all")
        } else if cur.is_keyword(name, pos) {
            find_keyword(cur.verb, cur.subcommand(), name)
                .expect("is_keyword matched a clause in CLAUSE_DEFS")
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

        let clause_key = match (def.id, is_flag) {
            ("json", false) => "returning",
            ("wait", false) => "then",
            (id, _) => id,
        };
        cur.clauses.insert(clause_key, pos);

        if conflicting_demo_clause(cur, op, clause_key) {
            return Err(cur.err(
                pos,
                "--boundaries and --benchmark cannot be combined with each other or with --repo / --since",
                "",
            ));
        }

        match def.kind {
            ClauseKind::Value { slot, example, label, .. } => {
                let v = value(cur, pos, attached, is_flag, example)?;
                set_once(slot(op), v, cur, pos, label)?;
            }
            ClauseKind::Bool { slot, label, .. } => {
                set_flag(slot(op), cur, pos, label)?;
            }
            ClauseKind::Map { slot, hint, .. } => {
                assignments(cur, pos, attached, slot(op), hint)?;
            }
            ClauseKind::Custom { .. } => match clause_key {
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
                "confirmed" => set_flag(&mut op.confirm, cur, pos, "confirm")?,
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
                        "model" => crate::ritual::Floor::Model,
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
                        clause_key,
                        cur,
                        pos,
                        attached,
                        is_flag,
                        op,
                        &mut scope_open,
                        &mut after_select,
                    )?;
                }
                _ => unreachable!("clause table and match are out of step: `{clause_key}`"),
            },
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
    if let Some(v) = op.version {
        out.push(if kw { "version".into() } else { "--version".into() });
        out.push(v.to_string());
    }
    if op.all {
        out.push(if kw { "all".into() } else { "--all".into() });
    }
    for s in &op.scopes {
        if kw {
            out.push("from".into());
            out.push(s.reagent.clone());
        } else {
            out.push(format!("--from={}", s.reagent));
        }
        if let Some(v) = s.version {
            out.push(if kw { "version".into() } else { "--version".into() });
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
    for c in CLAUSE_DEFS {
        // `within` is rendered after `then return` / `--wait` for natural reading.
        if c.id == "within" || c.id == "help" {
            continue;
        }
        match c.kind {
            ClauseKind::Value { get, .. } => {
                if let Some(v) = get(op) {
                    if kw {
                        if let Some(k) = c.keyword {
                            out.push(k.into());
                            out.push(v.clone());
                        }
                    } else if let Some(f) = c.flag {
                        out.push(format!("--{f}={v}"));
                    }
                }
            }
            ClauseKind::Map { get, .. } => {
                let map = get(op);
                if !map.is_empty() {
                    let lead = if kw {
                        c.keyword.expect("map clause has keyword").to_string()
                    } else {
                        format!("--{}", c.flag.expect("map clause has flag"))
                    };
                    push_assignments(&mut out, &lead, map);
                }
            }
            ClauseKind::Bool { get, .. } => {
                if !get(op) || (c.id == "dry-run" && rehearse) {
                    continue;
                }
                if c.id == "check-all" && kw {
                    out.extend(["check".into(), "all".into()]);
                } else if c.id == "confirm" && kw && op.verb == "offering" {
                    out.push("confirmed".into());
                } else if kw {
                    if let Some(k) = c.keyword {
                        out.push(k.into());
                    } else if let Some(f) = c.flag {
                        out.push(format!("--{f}"));
                    }
                } else if let Some(f) = c.flag {
                    out.push(format!("--{f}"));
                }
            }
            ClauseKind::Custom { .. } => {}
        }
    }
    if let Some(n) = op.limit {
        out.push(if kw { "limit".into() } else { "--limit".into() });
        out.push(n.to_string());
    }
    if let Some(n) = op.seq {
        out.push(if kw { "seq".into() } else { "--seq".into() });
        out.push(n.to_string());
    }
    if let Some(floor) = op.hold {
        let v = match floor {
            crate::ritual::Floor::Always => "always",
            crate::ritual::Floor::Model => "model",
            crate::ritual::Floor::Never => "never",
        };
        if kw {
            out.push("warded".into());
            out.push(v.into());
        } else {
            out.push(format!("--hold={v}"));
        }
    }
    if let Some(open) = op.open_targets {
        let v = if open { "open" } else { "closed" };
        if kw {
            out.push("targets".into());
            out.push(v.into());
        } else {
            out.push(format!("--targets={v}"));
        }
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
    if let Some(v) = &op.timeout {
        if kw {
            out.push("within".into());
            out.push(v.clone());
        } else {
            out.push(format!("--timeout={v}"));
        }
    }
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
        ("self-install dev repo ./checkout bin-dir /opt/bin returning json", "self-install --dev --repo ./checkout --bin-dir /opt/bin --json"),
        ("self-install system sha256 abc123 bin-dir /usr/local/bin", "self-install --system --sha256 abc123 --bin-dir /usr/local/bin"),
        ("self-install allow-downgrade force-unknown-schema", "self-install --allow-downgrade --force-unknown-schema"),
        ("doctor bin-dir /usr/local/bin returning json", "doctor --bin-dir /usr/local/bin --json"),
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
        ("offering accept pr-1 confirmed", "proposal accept pr-1 --confirm"),
        ("offering accept pr-1 confirmed returning json", "proposal accept pr-1 --confirm --json"),
        ("offering submit ./r.yaml", "proposal submit ./r.yaml"),
        ("offering submit ./r.yaml revising 1", "proposal submit ./r.yaml --revises 1"),
        ("offering submit ./r.yaml revising latest returning json", "proposal submit ./r.yaml --revises latest --json"),
        ("offering candidates", "proposal candidates"),
        ("offering candidates inbox-triage returning json", "proposal candidates inbox-triage --json"),
        ("offering tighten inbox-triage", "proposal tighten inbox-triage"),
        ("cantrip list returning json", "helper list --json"),
        ("cantrip learn ./norm.yaml", "helper learn ./norm.yaml"),
        ("cantrip cast norm-tag given text=hi returning json", "helper cast norm-tag --arg text=hi --json"),
        ("cantrip forget norm-tag", "helper forget norm-tag"),
        ("offering reject pr-1", "proposal reject pr-1"),
        ("glean classify-message 10 against ./set.yaml", "sample classify-message 10 --against ./set.yaml"),
        ("drill route-form against ./d.yaml", "cases route-form --against ./d.yaml"),
        ("attune loom/qwen", "probe loom/qwen"),
        ("attune loom/qwen returning json", "probe loom/qwen --json"),
        ("drill scan against ./d.yaml given root=/home/me/Work", "cases scan --against ./d.yaml --arg root=/home/me/Work"),
        ("invoke bench reading gold=./g.json", "run bench --arg-file gold=./g.json"),
        ("invoke bench then return json brief", "run bench --wait --json --brief"),
        ("invoke bench then return json full", "run bench --wait --json --full"),
        ("elegy s-1 brief returning json", "record s-1 --brief --json"),
        ("elegy s-1 full returning json", "record s-1 --full --json"),
        ("satchel file.list returning json", "tools file.list --json"),
        ("validate ./r.yaml full returning json", "compile ./r.yaml --full --json"),
        ("inscribe ./r.yaml replacement confirm", "save ./r.yaml --replace --confirm"),
        ("rite start ./r.yaml reading hunts=./h.json given n=2", "workflow start ./r.yaml --arg-file hunts=./h.json --arg n=2"),
        ("graveyard children s-1 returning json", "history --children s-1 --json"),
        ("grant check bughunt-bench", "allow check bughunt-bench"),
        ("grant check scan given root=/srv/notes reading gold=./g.json returning json", "allow check scan --arg root=/srv/notes --arg-file gold=./g.json --json"),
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
            "pool kill compute presence ./id_ed25519_sk returning json",
            "pools kill compute --presence ./id_ed25519_sk --json",
        ),
    ];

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
    fn every_verb_and_clause_table_is_consistent() {
        let mut seen_verbs = std::collections::BTreeSet::new();
        for v in VERBS {
            assert!(seen_verbs.insert(v.ritual), "duplicate ritual verb {}", v.ritual);
            if !v.plain.is_empty() {
                assert!(seen_verbs.insert(v.plain), "duplicate plain verb {}", v.plain);
            }
        }
        let mut seen_ids = std::collections::BTreeSet::new();
        let mut seen_flags = std::collections::BTreeSet::new();
        for c in CLAUSE_DEFS {
            assert!(seen_ids.insert(c.id), "duplicate clause id {}", c.id);
            if let Some(flag) = c.flag {
                assert!(seen_flags.insert(flag), "duplicate flag --{flag}");
            }
        }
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
        for name in ["parent", "scope", "signing", "custody", "template", "expires", "seq"] {
            assert_eq!(p(&format!("run {name}")).unwrap().positionals, [name]);
            assert_eq!(p(&format!("org show {name}")).unwrap().positionals, ["show", name]);
            assert_eq!(p(&format!("familiar allow {name} template")).unwrap().positionals,
                ["allow", name, "template"]);
            assert_eq!(p(&format!("peer remove {name}")).unwrap().positionals, ["remove", name]);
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
                "grant inbox-triage from mail selecting move on folder=Inbox warded model",
                "allow inbox-triage --from mail --select move --on folder=Inbox --hold model",
                Some(crate::ritual::Floor::Model),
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
        assert!(p("grant r from file selecting write_text warded sometimes").is_err());
        assert!(p("allow r --from file --select write_text --targets maybe").is_err());
        assert!(p("run r --hold always").is_err());
    }

    #[test]
    fn scope_operator_and_owner_have_paired_keyword_and_flag_spellings() {
        let s_kw = p("scope show operator:alice effective").unwrap();
        let s_fl = p("scope show operator:alice --effective").unwrap();
        let c_fl = p("charter show operator:alice --effective").unwrap();
        assert_eq!(s_kw, s_fl);
        assert_eq!(s_kw, c_fl);
        assert!(s_kw.effective);
        assert_eq!(s_kw.verb, "charter");

        let set_p = p("scope set operator:alice scope.yaml").unwrap();
        let set_t = p("charter set operator:alice scope.yaml").unwrap();
        assert_eq!(set_p, set_t);
        assert!(p("scope set operator:alice scope.yaml --effective").is_err());

        let op_new_kw = p("operator new alice template author parent boss").unwrap();
        let op_new_fl = p("operator new alice --template author --parent boss").unwrap();
        assert_eq!(op_new_kw, op_new_fl);
        assert_eq!(op_new_kw.template.as_deref(), Some("author"));
        assert_eq!(op_new_kw.parent.as_deref(), Some("boss"));

        let op_add_kw = p("operator add alice template reviewer key ed25519:AAA parent boss").unwrap();
        let op_add_fl = p("operator add alice --template reviewer --key ed25519:AAA --parent boss").unwrap();
        assert_eq!(op_add_kw, op_add_fl);

        let own_kw = p("owner key init key ed25519:AAA").unwrap();
        let own_fl = p("owner key init --key ed25519:AAA").unwrap();
        assert_eq!(own_kw, own_fl);
        assert_eq!(own_kw.key.as_deref(), Some("ed25519:AAA"));

        // Retired `rbac` verb is no longer accepted.
        assert!(p("rbac list").is_err());
    }

    #[test]
    fn render_round_trips_file_schema_format_hold_and_targets() {
        for cmd in [
            "bind m-1 as notes file ./notes.txt",
            "bid m-1 to summarize schema {\"type\":\"object\"}",
            "audit export ./out.json format ndjson",
            "grant r from file selecting write_text warded always targets open",
            "grant r from file selecting write_text warded never targets closed",
        ] {
            let op = p(cmd).unwrap_or_else(|e| panic!("{cmd}: {e}"));
            for style in [Style::Keyword, Style::Flag] {
                let rendered = render(&op, style);
                let again = parse(&rendered)
                    .unwrap_or_else(|e| panic!("{cmd} rendered as {style:?} ({rendered:?}): {e}"));
                assert_eq!(op, again, "{cmd} as {style:?} ({rendered:?})");
            }
        }
    }

    #[test]
    fn strict_and_effective_reject_attached_values() {
        for cmd in [
            "run r --replay ./c.json --strict=bogus",
            "invoke r --replay ./c.json --strict=true",
            "scope show operator:alice --effective=bogus",
            "charter show operator:alice --effective=true",
        ] {
            let err = p(cmd).expect_err(cmd);
            assert!(
                err.msg.contains("does not take a value"),
                "{cmd}: {err:?}"
            );
        }
    }

    #[test]
    fn suggestions_only_propose_real_flag_and_keyword_spellings() {
        assert_ne!(suggest_flag("grant", None, "warde"), Some("warded"));
        assert_ne!(suggest_flag("grant", None, "warded"), Some("warded"));
        assert_eq!(suggest_flag("grant", None, "hld"), Some("hold"));
        let err = p("allow r --warde").unwrap_err();
        assert!(!err.msg.contains("--warded"), "{err:?}");

        assert_ne!(suggest_keyword("grant", None, "hld"), Some("hold"));
        assert_ne!(suggest_keyword("grant", None, "hold"), Some("hold"));
        assert_eq!(suggest_keyword("grant", None, "warde"), Some("warded"));
        let err = p("grant r hld").unwrap_err();
        assert!(!err.msg.contains("`hold`"), "{err:?}");

        assert_ne!(suggest_keyword("inscribe", None, "check-al"), Some("check-all"));
        assert_eq!(suggest_flag("inscribe", None, "check-al"), Some("check-all"));
        let err = p("inscribe r check-al").unwrap_err();
        assert!(!err.msg.contains("`check-all`"), "{err:?}");
    }

    #[test]
    fn attuning_is_a_flag_escaped_target_name() {
        for cmd in ["invoke attuning --arg x=1", "run attuning --arg x=1"] {
            let op = p(cmd).unwrap_or_else(|e| panic!("{cmd}: {e}"));
            assert_eq!(op.positionals, ["attuning"], "{cmd}");
            assert_eq!(op.args.get("x").map(String::as_str), Some("1"), "{cmd}");
        }
        let err = p("invoke attuning loom").unwrap_err();
        assert_eq!(err.msg, "give a ritual name before the clause `attuning`");
    }

    #[test]
    fn wave2c_petition_explain_and_r_core_paired_spellings() {
        let kw = p("petition explain p-123 within 30s").unwrap();
        let fl = p("approval explain p-123 --timeout 30s").unwrap();
        assert_eq!(kw, fl);
        assert_eq!(kw.verb, "petition");
        assert_eq!(kw.positionals, ["explain", "p-123"]);
        assert_eq!(kw.timeout.as_deref(), Some("30s"));

        let kw_show = p("petition show p-123 explaining within 45s").unwrap();
        let fl_show = p("approval show p-123 --explain --timeout 45s").unwrap();
        assert_eq!(kw_show, fl_show);
        assert!(kw_show.explain);
        assert_eq!(kw_show.timeout.as_deref(), Some("45s"));

        let kw_rc = p("exhume ./out.jsonl r-core").unwrap();
        let fl_rc = p("dataset export ./out.jsonl --r-core").unwrap();
        assert_eq!(kw_rc, fl_rc);
        assert!(kw_rc.r_core);
    }

    #[test]
    fn self_install_and_doctor_have_paired_keyword_and_flag_spellings() {
        let kw = p("self-install dev repo ./checkout bin-dir /opt/bin sha256 ab12").unwrap();
        let fl = p("self-install --dev --repo ./checkout --bin-dir /opt/bin --sha256 ab12").unwrap();
        assert_eq!(kw, fl);
        assert_eq!(kw.verb, "self-install");
        assert!(kw.dev && !kw.system);
        assert_eq!(kw.demo_repo.as_deref(), Some("./checkout"));
        assert_eq!(kw.bin_dir.as_deref(), Some("/opt/bin"));
        assert_eq!(kw.sha256.as_deref(), Some("ab12"));
        let sys = p("self-install --system --sha256 ab12 --dry-run").unwrap();
        assert!(sys.system && sys.dry_run);
        let forced = p("self-install allow-downgrade force-unknown-schema").unwrap();
        assert_eq!(forced, p("self-install --allow-downgrade --force-unknown-schema").unwrap());
        assert!(forced.allow_downgrade && forced.force_unknown_schema);
        assert!(p("doctor --allow-downgrade").is_err());
        assert!(p("doctor --force-unknown-schema").is_err());
        assert_eq!(p("doctor bin-dir /opt/bin").unwrap(), p("doctor --bin-dir /opt/bin").unwrap());
        // Scoped: these words are clauses only on their commands.
        assert!(p("doctor --dev").is_err());
        assert!(p("doctor --system").is_err());
        assert!(p("run --sha256 x").is_err());
        assert_eq!(p("run dev").unwrap().positionals, ["dev"]);
        assert_eq!(p("run system").unwrap().positionals, ["system"]);
        assert!(p("doctor extra").is_err(), "doctor takes no positionals");
        for cmd in ["self-install dev repo ./checkout bin-dir /opt/bin sha256 ab12", "doctor bin-dir /opt/bin"] {
            let op = p(cmd).unwrap();
            for style in [Style::Keyword, Style::Flag] {
                let again = parse(&render(&op, style)).unwrap_or_else(|e| panic!("{cmd} {style:?}: {e}"));
                assert_eq!(again, op, "{cmd} {style:?}");
            }
        }
    }

    #[test]
    fn temper_and_inquest_have_paired_keyword_and_flag_spellings() {
        let t_kw = p("temper ./cand.json repo ./my-repo").unwrap();
        let t_fl = p("temper ./cand.json --repo ./my-repo").unwrap();
        let t_pl = p("select ./cand.json --repo ./my-repo").unwrap();
        assert_eq!(t_kw, t_fl);
        assert_eq!(t_kw, t_pl);
        assert_eq!(t_kw.verb, "temper");
        assert_eq!(t_kw.positionals, ["./cand.json"]);
        assert_eq!(t_kw.demo_repo.as_deref(), Some("./my-repo"));

        let i_kw = p("inquest p-1234 repo ./my-repo budget 4 within 5s").unwrap();
        let i_fl = p("inquest p-1234 --repo ./my-repo --budget 4 --timeout 5s").unwrap();
        let i_pl = p("tribunal p-1234 --repo ./my-repo --budget 4 --timeout 5s").unwrap();
        assert_eq!(i_kw, i_fl);
        assert_eq!(i_kw, i_pl);
        assert_eq!(i_kw.verb, "inquest");
        assert_eq!(i_kw.positionals, ["p-1234"]);
        assert_eq!(i_kw.demo_repo.as_deref(), Some("./my-repo"));
        assert_eq!(i_kw.budget.as_deref(), Some("4"));
        assert_eq!(i_kw.timeout.as_deref(), Some("5s"));

        // Round-trip render in both Keyword and Flag styles.
        for cmd in [
            "temper ./cand.json repo ./my-repo",
            "inquest p-1234 repo ./my-repo budget 4 within 5s",
        ] {
            let op = p(cmd).unwrap_or_else(|e| panic!("{cmd}: {e}"));
            for style in [Style::Keyword, Style::Flag] {
                let rendered = render(&op, style);
                let again = parse(&rendered)
                    .unwrap_or_else(|e| panic!("{cmd} rendered as {style:?} ({rendered:?}): {e}"));
                assert_eq!(op, again, "{cmd} as {style:?} ({rendered:?})");
            }
        }

        // `budget` is rejected on `temper`.
        assert!(p("temper ./cand.json --budget 4").is_err());

        // Pitch #4: `brace` / `harden` paired keyword + flag + round-trip.
        let b_kw = p("brace ./fault.json repo ./my-repo").unwrap();
        let b_fl = p("brace ./fault.json --repo ./my-repo").unwrap();
        let b_pl = p("harden ./fault.json --repo ./my-repo").unwrap();
        assert_eq!(b_kw, b_fl);
        assert_eq!(b_kw, b_pl);
        assert_eq!(b_kw.verb, "brace");
        assert_eq!(b_kw.positionals, ["./fault.json"]);
        assert_eq!(b_kw.demo_repo.as_deref(), Some("./my-repo"));
        for style in [Style::Keyword, Style::Flag] {
            let rendered = render(&b_kw, style);
            let again = parse(&rendered).unwrap();
            assert_eq!(b_kw, again);
        }
        assert!(p("brace ./fault.json --budget 4").is_err());

        // Pitch #5: `repute` / `calibration` paired spellings.
        let p_kw = p("repute familiar-bot").unwrap();
        let p_pl = p("calibration familiar-bot").unwrap();
        assert_eq!(p_kw, p_pl);
        assert_eq!(p_kw.verb, "repute");
        assert_eq!(p_kw.positionals, ["familiar-bot"]);

        // Pitch #6: `apert` / `window` paired keyword + flag + round-trip.
        let a_kw = p("apert open cloister inner-authority for 30m repo ./my-repo").unwrap();
        let a_fl = p("apert open --cloister inner-authority --for 30m --repo ./my-repo").unwrap();
        let a_pl = p("window open --cloister inner-authority --for 30m --repo ./my-repo").unwrap();
        assert_eq!(a_kw, a_fl);
        assert_eq!(a_kw, a_pl);
        assert_eq!(a_kw.verb, "apert");
        assert_eq!(a_kw.positionals, ["open"]);
        assert_eq!(a_kw.cloister.as_deref(), Some("inner-authority"));
        assert_eq!(a_kw.apert_for.as_deref(), Some("30m"));
        assert_eq!(a_kw.demo_repo.as_deref(), Some("./my-repo"));
        let ac_kw = p("apert close repo ./my-repo").unwrap();
        let ac_fl = p("window close --repo ./my-repo").unwrap();
        assert_eq!(ac_kw, ac_fl);
        assert_eq!(ac_kw.verb, "apert");
        assert_eq!(ac_kw.positionals, ["close"]);
        for cmd in [
            "apert open cloister inner-authority for 30m repo ./my-repo",
            "apert close repo ./my-repo",
            "apert status",
        ] {
            let op = p(cmd).unwrap_or_else(|e| panic!("{cmd}: {e}"));
            for style in [Style::Keyword, Style::Flag] {
                let rendered = render(&op, style);
                let again = parse(&rendered).unwrap();
                assert_eq!(op, again, "{cmd} as {style:?} ({rendered:?})");
            }
        }
        assert!(p("apert close --cloister inner-authority").is_err());

        // Pitch #7: `feint` / `inoculate` and `whet` / `sharpen` paired keyword + flag + round-trip.
        let f_kw = p("feint ./foil.json simulating within 5s").unwrap();
        let f_fl = p("feint ./foil.json --simulate --timeout 5s").unwrap();
        let f_pl = p("inoculate ./foil.json --simulate --timeout 5s").unwrap();
        assert_eq!(f_kw, f_fl);
        assert_eq!(f_kw, f_pl);
        assert_eq!(f_kw.verb, "feint");
        assert_eq!(f_kw.positionals, ["./foil.json"]);
        assert!(f_kw.simulate);
        assert_eq!(f_kw.timeout.as_deref(), Some("5s"));

        let w_kw = p("whet lapse-1 repo ./my-repo").unwrap();
        let w_fl = p("whet lapse-1 --repo ./my-repo").unwrap();
        let w_pl = p("sharpen lapse-1 --repo ./my-repo").unwrap();
        assert_eq!(w_kw, w_fl);
        assert_eq!(w_kw, w_pl);
        assert_eq!(w_kw.verb, "whet");
        assert_eq!(w_kw.positionals, ["lapse-1"]);
        assert_eq!(w_kw.demo_repo.as_deref(), Some("./my-repo"));
        for cmd in [
            "feint ./foil.json simulating within 5s",
            "whet lapse-1 repo ./my-repo",
        ] {
            let op = p(cmd).unwrap_or_else(|e| panic!("{cmd}: {e}"));
            for style in [Style::Keyword, Style::Flag] {
                let rendered = render(&op, style);
                let again = parse(&rendered).unwrap();
                assert_eq!(op, again, "{cmd} as {style:?} ({rendered:?})");
            }
        }
    }

    #[test]
    fn r24_0002_double_dash_stops_flag_parsing_for_petition_and_proposal() {
        let pet = p("petition permit --json -- --all").unwrap();
        assert!(pet.json);
        assert!(!pet.all, "--all after `--` must not set op.all");
        assert_eq!(pet.positionals, ["permit", "--all"]);

        let prop = p("proposal accept --confirm --json -- prop-123").unwrap();
        assert!(prop.json);
        assert!(prop.confirm);
        assert_eq!(prop.positionals, ["accept", "prop-123"]);
    }
}
