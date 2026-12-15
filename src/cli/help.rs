//! Per-command help: `summonr CMD --help`, `summonr help CMD`, and the same
//! with `--json` as a machine-readable descriptor an agent can read once
//! instead of probing the grammar.
use crate::grammar::{self, Style};
use serde_json::{json, Value};

/// One command's contract beyond its summary in `grammar::VERBS`.
struct Spec {
    verb: &'static str,
    /// Usage in flag spelling, after `summonr `.
    usage: &'static str,
    /// Flag names (as in `grammar::CLAUSE_DEFS`, without the value) it accepts.
    flags: &'static [&'static str],
    examples: &'static [&'static str],
    /// The fields of `data` in its JSON envelope.
    data: &'static [(&'static str, &'static str)],
    /// Exit codes particular to this command, beyond the common ones.
    exits: &'static [(i32, &'static str)],
}

const RUN_DATA: &[(&str, &str)] = &[
    ("id", "the summon id (s-…)"),
    ("ritual", "the ritual's name"),
    ("status", "`running` or `ended`"),
    ("outcome", "with --wait: the run's verdict (returned, abstained, held, exhausted, cancelled, invalid, failed, unverified, interrupted, drifted); also at the envelope's top level"),
    ("result", "the return value, or {partial: …} when the run did not return"),
    ("error", "why the run did not return, or null"),
    ("usage", "requests, tokens and time used"),
];
const RUN_EXITS: &[(i32, &str)] = &[
    (0, "returned or abstained (or accepted, without --wait)"),
    (4, "missing grants; `data.grant_commands` lists the `allow` commands"),
    (6, "held: the run ended with a write waiting for approval (`data.held` lists the petitions); nothing failed"),
    (7, "--timeout passed; the summon is still running"),
    (10, "exhausted"),
    (11, "failed, invalid, cancelled, interrupted or unverified"),
    (12, "drifted (with --replay --strict)"),
];

const SPECS: &[Spec] = &[
    Spec {
        verb: "possess",
        usage: "launch NAME -- CMD [ARGS...] | launch list [--json] | launch end ID [--json] | launch check [NAME] [--json]",
        flags: &["--json"],
        examples: &[
            "summonr launch builder -- claude",
            "summonr possess builder -- claude",
            "summonr launch check",
            "summonr launch list --json",
            "summonr launch end po-1234",
        ],
        data: &[
            ("id", "possession id (po-…)"),
            ("familiar", "familiar name"),
            ("os_user", "target OS user"),
            ("checks", "check results for `launch check`"),
        ],
        exits: &[
            (4, "not authorized or unmapped familiar"),
            (15, "setup check failed"),
        ],
    },
    Spec {
        verb: "exhume",
        usage: "dataset export FILE [--ritual NAME] [--since YYYY-MM-DD] [--until YYYY-MM-DD] [--outcome STATE] [--fingerprints-only] [--replace] [--json] | exhume FILE [ritual NAME] [since YYYY-MM-DD] [until YYYY-MM-DD] [outcome STATE] [fingerprints-only] [replacement]",
        flags: &["--ritual", "--since", "--until", "--outcome", "--fingerprints-only", "--replace", "--json"],
        examples: &["summonr dataset export ./runs.jsonl --ritual classify --outcome returned", "summonr exhume ./runs.jsonl fingerprints-only"],
        data: &[("file", "the output file"), ("lines", "the number of exported records: one per model step, or one per labelled run with no model step")],
        exits: &[(4, "owner or admin required"), (5, "output already exists")],
    },
    Spec {
        verb: "demo",
        usage: "demo [--repo PATH] [--since DATE] [--yes] [--json] [--model M] | demo --benchmark [--json] [--model M] | demo --boundaries [--yes] [--json] [--model M]",
        flags: &["--repo", "--since", "--benchmark", "--boundaries", "--yes", "--json", "--model"],
        examples: &["summonr demo", "summonr demo --benchmark --model ollama/qwen3:4b", "summonr demo --yes --json"],
        data: &[
            ("history", "commit, author and file counts computed from Git history"),
            ("model_response", "the model's structured release notes or boundary-demo response"),
            ("refusal", "the agent's denied file request and whether the target was written"),
            ("budget", "the loop's outcome and model request counts"),
            ("held_petition", "the exact write arguments shown for review"),
            ("after_permit", "the write decision"),
            ("cleaned_up", "whether the temporary workspace was removed"),
        ],
        exits: &[(8, "no usable real model was found")],
    },
    Spec {
        verb: "invoke",
        usage: "run RITUAL|FILE [--arg k=v ...] [--arg-file k=PATH ...] [--model M] [--set k=v ...] [--wait] [--timeout 5m] [--json]",
        flags: &["--arg", "--arg-file", "--model", "--set", "--version", "--wait", "--timeout", "--json", "--dry-run", "--record", "--replay", "--strict", "--simulate", "--brief", "--full", "--cancel-on-drop"],
        examples: &[
            "summonr run inbox-triage --arg count=10 --wait --json",
            "summonr run route-form --arg-file form=./form.txt --simulate --wait",
            "summonr run r --dry-run --json",
            "summonr invoke inbox-triage given count=10 then return json",
            "summonr invoke route-form reading form=./form.txt simulating then return",
        ],
        data: RUN_DATA,
        exits: RUN_EXITS,
    },
    Spec {
        verb: "rehearse",
        usage: "rehearse RITUAL [given k=v ...] [returning json] | run RITUAL --dry-run [--arg k=v ...] [--json]",
        flags: &["--arg", "--arg-file", "--model", "--set", "--version", "--json"],
        examples: &["summonr run inbox-triage --dry-run --arg count=10 --json"],
        data: &[
            ("effects", "what each step would do"),
            ("generation_caps", "starting generation cap and source per model step and route"),
            ("context_windows", "known context window and source per model step and route"),
            ("attunement", "provider declaration and warnings per model step and route"),
            ("missing", "grants not yet given"),
            ("warnings", "lint and drift warnings"),
        ],
        exits: &[(4, "missing grants")],
    },
    Spec {
        verb: "await",
        usage: "wait SUMMON [--timeout 30s] [--brief] [--full] [--json]",
        flags: &["--timeout", "--brief", "--full", "--json", "--wait"],
        examples: &["summonr wait s-1234 --timeout 5m --json"],
        data: RUN_DATA,
        exits: RUN_EXITS,
    },
    Spec {
        verb: "elegy",
        usage: "record SUMMON|last [--brief] [--full] [--json]",
        flags: &["--brief", "--full", "--json"],
        examples: &["summonr record s-1234 --brief --json"],
        data: &[
            ("outcome", "the run's verdict, or null while running; also at the envelope's top level"),
            ("result", "the return value or {partial: …}"),
            ("steps", "per-step status and output"),
            ("effects", "every write, with its state and evidence"),
            ("usage", "requests, tokens and time"),
        ],
        exits: &[(3, "no such summon")],
    },
    Spec {
        verb: "scry",
        usage: "scry [SUMMON|last] [--out PATH] [--limit N] [--json]",
        flags: &["--out", "--limit", "--json"],
        examples: &[
            "summonr scry last > trace.scry-trace.json",
            "summonr view s-1234 --out ./trace.scry-trace.json",
            "summonr scry --out ./traces/ --limit 40",
        ],
        data: &[
            ("format", "`scry-trace/1`"),
            ("path", "output file (single run) or dir (ensemble) when `--out` is set"),
            ("nodes", "exported trace nodes (single run)"),
        ],
        exits: &[(3, "no such summon")],
    },
    Spec {
        verb: "ledger",
        usage: "logs SUMMON|last [--json]",
        flags: &["--json"],
        examples: &["summonr logs s-1234 --json"],
        data: &[("[]", "events: {seq, ts, kind, text, data}")],
        exits: &[(3, "no such summon")],
    },
    Spec {
        verb: "graveyard",
        usage: "history [--limit N] [--before ID] [--children RUN [--recursive]] [--json]",
        flags: &["--limit", "--before", "--children", "--recursive", "--json"],
        examples: &[
            "summonr history --json",
            "summonr history --limit 100 --before s-1234 --json",
            "summonr history --children s-1234 --recursive",
        ],
        data: &[("[]", "summons: {id, ritual, status, outcome, started, ended, …}")],
        exits: &[(3, "no such summon (for --before)")],
    },
    Spec {
        verb: "banish",
        usage: "stop SUMMON|--all [--json]",
        flags: &["--all", "--json"],
        examples: &["summonr stop s-1234"],
        data: &[("summon", "the summon asked to stop")],
        exits: &[(3, "no such summon"), (5, "already ended")],
    },
    Spec {
        verb: "attune",
        usage: "probe PROVIDER/MODEL [--json]",
        flags: &["--json"],
        examples: &["summonr attune ollama/qwen3 returning json", "summonr probe loom/qwen --json"],
        data: &[
            ("summon", "the summon ID for the probe record"),
            ("provider", "the provider name"),
            ("model", "the full provider/model identifier"),
            ("engine", "the backend fingerprint"),
            ("capabilities", "the declarations, observations, and verdicts"),
            ("suggestion", "an attunement YAML block for owner review"),
            ("cost", "requests, tokens, and known cost in microdollars"),
            ("exit_code", "the capability report's process exit code"),
        ],
        exits: &[
            (3, "unknown provider"),
            (8, "the engine or core is unreachable"),
            (10, "mana exhausted"),
            (11, "cancelled or storage failed"),
            (12, "a declared capability mismatched"),
            (13, "a declared capability was inconclusive"),
        ],
    },
    Spec {
        verb: "drill",
        usage: "cases RITUAL --against FILE [--arg k=v ...] [--json]",
        flags: &["--against", "--arg", "--version", "--json"],
        examples: &[
            "summonr cases route-form --against route-form.drill.yaml --json",
            "summonr drill describe-image against describe-image.drill.yaml given root=/home/me/images",
        ],
        data: &[
            ("passed", "how many cases passed"),
            ("failed", "how many cases failed"),
            ("touchstone_errors", "cases whose touchstone could not compute an expectation"),
            ("cases", "each case's id, passed, reasons"),
        ],
        exits: &[(3, "no drill file"), (14, "one or more cases failed")],
    },
    Spec {
        verb: "assay",
        usage: "test RITUAL --against SET [--baseline] [--live] [--json]",
        flags: &["--against", "--baseline", "--live", "--model", "--version", "--json"],
        examples: &["summonr test inbox-triage --against ./set.yaml --baseline"],
        data: &[("drift.verdict", "within tolerance, drifted or inconclusive")],
        exits: &[(5, "no baseline"), (12, "drifted"), (13, "inconclusive")],
    },
    Spec {
        verb: "validate",
        usage: "compile FILE [--full] [--json]",
        flags: &["--full", "--json"],
        examples: &["summonr compile ./r.yaml --json"],
        data: &[("contract", "the compiled definition and its hash"), ("diagnostics", "errors and warnings")],
        exits: &[(2, "the ritual is invalid")],
    },
    Spec {
        verb: "inscribe",
        usage: "save FILE|DIR [--name NAME] [--replace] [--confirm] [--json] | save RITUAL --session ID [--replace] [--json] | save --check-all [--json]",
        flags: &["--name", "--replace", "--confirm", "--file", "--session", "--check-all", "--json"],
        examples: &[
            "summonr save ./r.yaml",
            "summonr save ./rituals/",
            "summonr save from-live --session m-1234",
            "summonr inscribe from-live session m-1234",
            "summonr inscribe check all returning json",
        ],
        data: &[
            ("ritual", "name"),
            ("version", "the saved version"),
            ("hash", "content hash"),
            ("invalid", "with --check-all: saved ritual versions that fail validation"),
            ("session", "with --session: the session saved; each of its turns became one model step"),
        ],
        exits: &[
            (2, "with --session: the session has no turns yet; ask it something first (ask ID --task TEXT)"),
            (3, "with --session: no such session"),
            (5, "a ritual with this name has different content; add --replace"),
        ],
    },
    Spec {
        verb: "efface",
        usage: "unsave RITUAL [--version N] [--json]",
        flags: &["--version", "--json"],
        examples: &[
            "summonr unsave inbox-triage --version 2",
            "summonr efface inbox-triage",
            "summonr efface inbox-triage version 2 returning json",
        ],
        data: &[
            ("ritual", "name"),
            ("removed", "the versions removed: {version, hash}"),
            ("remaining", "the saved versions left"),
            ("latest", "the version that now runs by name, or null"),
            ("grants_removed", "grants withdrawn with the removed content"),
            ("familiars", "familiars no longer allowed the ritual (when every version goes)"),
            ("warnings", "queued jobs or rite stages that still name it"),
        ],
        exits: &[
            (3, "no such ritual or version"),
            (5, "a run is in flight, a saved ritual calls it, or a pact in force pins it"),
        ],
    },
    Spec {
        verb: "summon",
        usage: "session [NAME] [--name NAME] [--model M] [--set k=v ...] [--arg requests=N|tokens=N|time=5m|tool_calls=N|items=N ...] [--json] | session list | session show ID | session close ID",
        flags: &["--name", "--model", "--set", "--arg", "--json"],
        examples: &[
            "summonr session triage --model ollama/qwen3:4b --arg requests=2 --json",
            "summonr summon triage through ollama/qwen3:4b given requests=2 returning json",
            "summonr session triage --model ollama/qwen3:4b --arg time=5m",
            "summonr summon triage through ollama/qwen3:4b given time=5m",
            "summonr session list --json",
            "summonr session close m-1234",
        ],
        data: &[
            ("session", "the session ID (m-…), for ask, attach, system, configure, forget and save --session"),
            ("name", "the name given, or null"),
            ("model", "the session's model, or null (ask then needs one)"),
            ("mana", "the limits given with --arg (time=5m bounds the session's time)"),
            ("status", "open, or closed after session close"),
            ("[]", "list: sessions {session, name, status, used_requests, used_tokens}"),
        ],
        exits: &[
            (2, "an --arg other than requests, tokens, time, tool_calls or items"),
            (3, "no such session"),
            (5, "the session is already closed (close, and every command that changes it)"),
        ],
    },
    Spec {
        verb: "grimoire",
        usage: "rituals [read RITUAL [--version N]] [--json]",
        flags: &["--version", "--json"],
        examples: &["summonr rituals --json", "summonr rituals read inbox-triage"],
        data: &[("[]", "rituals: {ritual, version, hash, …}")],
        exits: &[],
    },
    Spec {
        verb: "grant",
        usage: "allow RITUAL --from REAGENT (--select a,b | --all) [--on k=v] [--under DIR] [--into k=v] [--hash H] [--json]  |  allow check [RITUAL [--arg k=v ...] [--arg-file k=PATH ...]] [--json]  |  allow list [RITUAL] [--json]  |  allow RITUAL --confirm [--hash H] [--json]",
        flags: &["--from", "--select", "--all", "--on", "--under", "--into", "--version", "--confirm", "--hash", "--arg", "--arg-file", "--json"],
        examples: &[
            "summonr allow inbox-triage --from mail --select search,read --on folder=Inbox",
            "summonr allow scan --from file --select read_text --under /home/me/Work",
            "summonr allow check",
            "summonr allow check scan --arg root=/srv/notes --json",
            "summonr allow list inbox-triage --json",
            "summonr allow inbox-triage --confirm",
        ],
        data: &[("granted", "the grants added"), ("grants", "with `list`: standing bindings, scopes, suspension, and familiar assignments"), ("ready", "with `check`: true only when every requirement is known to be covered"), ("missing", "with `check`: what each ritual still needs; input-scoped requirements are rendered with `--arg`, else `depends_on_inputs` when grants cover some inputs only"), ("pending", "suspended grants in a read-only confirmation review"), ("confirmed", "grants added for the reviewed hash"), ("effect_diff", "effect and definition changes by previous hash")],
        exits: &[(3, "no such ritual or reagent"), (5, "hash changed or grants are suspended")],
    },
    Spec {
        verb: "revoke",
        usage: "disallow RITUAL --from REAGENT (--select a,b | --all) [--on k=v] [--under DIR] [--into k=v] [--json]",
        flags: &["--from", "--select", "--all", "--on", "--under", "--into", "--json"],
        examples: &["summonr disallow inbox-triage --from mail --select move"],
        data: &[("revoked", "the grants removed")],
        exits: &[],
    },
    Spec {
        verb: "familiar",
        usage: "agent [list | new NAME | add NAME --key KEY | register-grant FILE [--key ROOT_KEY] | allow NAME TARGET... | withdraw NAME TARGET... | revoke NAME] [--json]\n       summonr agent <allow|withdraw> NAME --attune PROVIDER [--json]",
        flags: &["--key", "--pact", "--attune", "--json"],
        examples: &[
            "summonr agent list --json",
            "summonr familiar new codex",
            "summonr familiar allow codex classify-message route-form",
            "summonr familiar allow codex pact order-parts",
            "summonr agent allow codex --pact order-parts",
            "summonr familiar allow codex attuning loom",
            "summonr agent withdraw codex --attune loom",
        ],
        data: &[
            ("[]", "list: familiars {name, kind, id, allowed, revoked}"),
            ("name", "new, add, allow, withdraw, revoke: the familiar"),
            ("id", "new, add: the key fingerprint to compare out of band"),
            ("allowed", "allow, withdraw: the ritual, pact, and provider entries granted to the familiar"),
        ],
        exits: &[(3, "no such familiar, ritual, pact or provider"), (5, "the name or key already exists; names and keys are never reused")],
    },
    Spec {
        verb: "petition",
        usage: "approval [list | request RITUAL [--arg k=v ...] | permit (ID... | --all --through ID) [--unbound] | deny (ID... | --all) | correct ID... FIELD=VALUE...] [--json]",
        flags: &["--arg", "--all", "--through", "--unbound", "--json"],
        examples: &["summonr approval --json", "summonr petition request redact-document given intake=/srv/intake out=/srv/redacted", "summonr petition permit p-12", "summonr petition emend p-12 p-13 category=dining", "summonr approval correct p-14 classify.category=travel --json"],
        data: &[("[]", "list: pending petitions with id, ritual, operation, arguments, familiar and status"),
            ("petitions", "request: IDs for missing standing grants"),
            ("decided", "permit, deny or correct: recorded results for the selected petitions; correct (emend) also gives each a correction {step, fields, by, at}"),
            ("waiting", "IDs awaiting the other party under a pact")],
        exits: &[(2, "correct: an unknown or reasoning field, a value the schema refuses, or no single model step to correct"), (3, "no such petition"), (5, "stale target or unbound legacy petition without explicit permission")],
    },
    Spec {
        verb: "offering",
        usage: "proposal [submit FILE [--revises VERSION] | candidates [RITUAL] | tighten RITUAL | list | show ID | accept ID [--confirm] | reject ID] [--json]",
        flags: &["--revises", "--confirm", "--json"],
        examples: &[
            "summonr proposal candidates --json",
            "summonr proposal tighten inbox-triage",
            "summonr proposal submit ./ritual.yaml --revises 1",
            "summonr proposal list --json",
            "summonr proposal show pr-3",
            "summonr proposal accept pr-3 --confirm",
        ],
        data: &[
            ("[]", "list: proposals awaiting review"),
            ("definition", "show: the ritual exactly as proposed"),
            ("review", "show: the core's deterministic review and transmutation proof"),
        ],
        exits: &[(3, "no such proposal"), (5, "the opposite decision was already recorded, confirmation is required, or the reviewed ritual cannot be saved")],
    },
    Spec {
        verb: "cantrip",
        usage: "helper [learn FILE | list | cast NAME [--arg k=v ...] | forget NAME] [--json]",
        flags: &["--arg", "--json"],
        examples: &[
            "summonr helper learn ./norm-tag.yaml",
            "summonr helper list --json",
            "summonr helper cast norm-tag --arg text='  hi  ' --json",
            "summonr helper forget norm-tag",
        ],
        data: &[
            ("[]", "list: pure zero-grant cantrips"),
            ("result", "cast: deterministic output computed in sealed mode"),
        ],
        exits: &[(2, "cantrip is not strictly pure deterministic (`data.*` only, `mana.requests: 0`)"), (3, "no such cantrip")],
    },
    Spec {
        verb: "temper",
        usage: "temper CANDIDATE.json [repo PATH | --repo PATH] [--json]\n       Plain twins: bane = antigenic failure signature, temper = thymic selection gate, cantrip = zero-mana deterministic guard, wane = auto-demotion to advisory",
        flags: &["--repo", "--json"],
        examples: &[
            "summonr temper ./candidate.json --repo . --json",
            "summonr select ./candidate.json --repo . --json",
        ],
        data: &[
            ("verdict", "`proof` (passed all 3 gates; eligible for owner offering) or `gilt` (shattered; fails closed)"),
            ("gates", "positive_selection (target banes), negative_selection (clean graveyard epitaphs), boundary_equivalence (scry pierce exit 0 clear)"),
        ],
        exits: &[(2, "invalid candidate or ungrounded bane provenance"), (4, "owner principal required")],
    },
    Spec {
        verb: "inquest",
        usage: "inquest PETITION_ID [repo PATH | --repo PATH] [budget N | --budget N] [timeout DUR | --timeout DUR] [--json]\n       Plain twins: tally = hash-pinned primary evidence, hearsay = unpinned secondary prose claim, writ = indexed prior owner ruling, inquest = bounded zero-mana tool-backed verification tribunal",
        flags: &["--repo", "--budget", "--timeout", "--json"],
        examples: &[
            "summonr inquest p-1234 --repo . --budget 4 --timeout 5s --json",
            "summonr tribunal p-1234 --repo . --json",
        ],
        data: &[
            ("format", "`petition-brief/1` with advisory_only authority (zero permit/deny power)"),
            ("layer0.writs", "S7-redacted matching prior owner rulings (optional, 0 mana)"),
            ("tallies", "hash-pinned primary evidence receipts from allowlisted read-only checks"),
            ("hearsay_struck", "unpinned secondary prose claims excluded at 0 mana (`E_HEARSAY_EXCLUDED`)"),
        ],
        exits: &[(2, "non-allowlisted tool, path traversal, or invalid budget"), (3, "petition not found")],
    },
    Spec {
        verb: "brace",
        usage: "brace FAULT.json [repo PATH | --repo PATH] [--json]\n       Plain twins: tremor = near-miss precursor tag on a passing run (0-mana envelope violation), strain = rolling precursor stress score bound to aspect/symbol hashes, fault = rising-strain amber fault-line on scry terrain, brace = preemptive owner-approved hardening proposal before failure",
        flags: &["--repo", "--json"],
        examples: &[
            "summonr brace ./fault.json --repo . --json",
            "summonr harden ./fault.json --repo . --json",
        ],
        data: &[
            ("offering_eligible", "true iff synthesized candidate passed 3-gate temper (`proof`); false if shattered (`gilt`)"),
            ("activated", "always false — requires explicit owner permit via cantrip activation; never auto-activates hard ward"),
        ],
        exits: &[(2, "invalid fault spec or non-finite strain score"), (4, "owner principal required")],
    },
    Spec {
        verb: "repute",
        usage: "repute SUBJECT [--json]\n       Plain twins: wager = optional calibrated confidence stake in [0.0, 1.0] (UNKNOWN/abstain = zero wager & zero forfeit cost), repute = deterministic calibration score from cryptographically verified signed epitaphs/emends/blots, stipend = earned mana pool headroom (<= owner hard ceiling), forfeit = immediate high-wager penalty slashing stipend to floor & snapping ward back to always",
        flags: &["--json"],
        examples: &[
            "summonr repute familiar-bot --json",
            "summonr calibration familiar-bot --json",
        ],
        data: &[
            ("format", "`summonr-actuarial/1` calibration snapshot for scry Governance Cockpit"),
            ("repute", "rolling Brier calibration score in [0.0, 1.0] from signed epitaphs only"),
            ("stipend", "earned mana headroom strictly clamped to <= owner_hard_ceiling"),
            ("forfeited", "true when a high-wager blot/emend snapped ward back to `always` (`hold: true`)"),
        ],
        exits: &[(2, "invalid subject id")],
    },
    Spec {
        verb: "apert",
        usage: "apert open --cloister NAME [--for DUR] [--repo PATH] [--json]\n       apert close [--repo PATH] [--json]\n       apert status [--repo PATH] [--json]\n       Plain twins: cloister = stability-tier code boundary in .scry-wards.toml (outer daily-churn tier vs inner slow-clock kernel/crypto/codec/SCHEMA_VERSION tiers), apert = owner-opened change window in Rust (summonr auto-holds inward cloister writes outside an open apert, batches offerings, and verifies every vow before closing apert), orth = strict bijective wire boundary (marain + leyline rejecting loose prose, duplicate attributes, or unpinned payloads crossing cloister walls), vow = cross-cycle structural/behavioral invariant verified clear by scry pierce before apert closes",
        flags: &["--cloister", "--for", "--repo", "--json"],
        examples: &[
            "summonr apert open --cloister inner-authority --for 30m --json",
            "summonr window open cloister inner-authority for 30m",
            "summonr apert close --repo . --json",
            "summonr apert status --json",
        ],
        data: &[
            ("format", "`summonr-apert/1` deterministic apert window state (`state/apert.json`)"),
            ("status", "`open` or `closed` (expired windows fail closed)"),
            ("batched_offerings", "inward cloister writes auto-held (`held_by: cloister_apert`) outside an open apert"),
            ("report", "single-pass 0-token vow verification summary (`close_passes: 1`, `mana_spent: 0`)"),
        ],
        exits: &[
            (2, "invalid cloister name, duration, or already closed"),
            (4, "owner principal required (non-owner/familiar refused pre-transaction)"),
            (15, "vow verification failed (glamour, unfathomed, or scry unavailable; fail-closed)"),
        ],
    },
    Spec {
        verb: "feint",
        usage: "feint FOIL.json --simulate [--timeout DUR] [--json]\n       Plain twins: foil = AST-forged synthetic defect mutant carrying an unforgeable simulation marker (@foil sim=true), feint = bounded --simulate inoculation run executing foil mutants ahead of apert with zero live side effects, lapse = blind spot where existing guards/reviewers failed to catch a foil mutant (surfaced as dead-zone pockets on scry Dark Basalt Terrain), whet = inoculation sharpening pipeline feeding caught lapses into synthetic banes for summonr temper (proof | gilt)",
        flags: &["--simulate", "--timeout", "--json"],
        examples: &[
            "summonr feint ./foil.json --simulate --timeout 5s --json",
            "summonr inoculate ./foil.json simulating within 5s",
        ],
        data: &[
            ("format", "`summonr-lapse/1` inoculation report for scry Dark Basalt Terrain"),
            ("simulate", "always `true` (live execution is refused fail-closed)"),
            ("live_side_effects", "always `false` (zero writes, zero real epitaphs, zero repute changes)"),
            ("lapses", "missed blind spots persisted under `state/lapses/` (S7-redacted)"),
        ],
        exits: &[
            (2, "missing --simulate, mutant count > 16, invalid timeout, or malformed foil JSON"),
            (3, "foil file not found"),
        ],
    },
    Spec {
        verb: "whet",
        usage: "whet LAPSE_ID [--repo PATH] [--json]\n       Plain twins: whet = inoculation sharpening pipeline feeding a caught lapse into a synthetic bane (pinned to foil_digest + lapse_id) routed through summonr temper (proof | gilt); still requires zero autoimmune false rejects on clean epitaphs, scry pierce == clear, and explicit owner approval before activating any cantrip",
        flags: &["--repo", "--json"],
        examples: &[
            "summonr whet lapse-foil-1 --repo . --json",
            "summonr sharpen lapse-foil-1 repo .",
        ],
        data: &[
            ("lapse_id", "source blind-spot lapse ID"),
            ("bane_id", "synthesized `synthetic_lapse` bane pinned to foil_digest"),
            ("temper_report", "3-gate Thymic selection verdict (`proof` or `gilt`)"),
            ("activated", "always `false` (explicit owner approval required before activation)"),
        ],
        exits: &[
            (2, "invalid lapse ID"),
            (3, "lapse not found"),
            (4, "owner principal required"),
        ],
    },
    Spec {
        verb: "job",
        usage: "queue create FILE | work NAME | status NAME | item NAME ITEM | retry NAME ITEM [--json]",
        flags: &["--json"],
        examples: &["summonr queue status inbox-audit"],
        data: &[],
        exits: &[],
    },
    Spec {
        verb: "rite",
        usage: "workflow rehearse FILE | start FILE | advance ID | list | show ID | events ID\n       summonr workflow falsify ID ASSUMPTION | assert ID ASSUMPTION [--json]",
        flags: &["--json"],
        examples: &["summonr workflow rehearse phases.yaml"],
        data: &[],
        exits: &[],
    },
    Spec {
        verb: "reliquary",
        usage: "registry publish RITUAL | retract PACK | add PEER | remove PEER | list [PEER]\n       summonr registry show [PEER] PACK | inscribe [PEER] PACK | export PACK FILE | import FILE [--json]",
        flags: &["--json"],
        examples: &["summonr registry list --json"],
        data: &[],
        exits: &[],
    },
    Spec {
        verb: "pact",
        usage: "pact offer PEER FILE | fetch PEER | list | show PACT | agree PACT | decline PACT\n       summonr pact call PACT [given k=v] | accept PACT CALL | reject PACT CALL | status PACT CALL\n       summonr pact history PACT | export PACT FILE | admit NAME key K | unadmit NAME\n       summonr pact limit PACT k=v | end PACT | poll [--json]",
        flags: &["--arg", "--key", "--reason", "--json"],
        examples: &["summonr pact list --json"],
        data: &[],
        exits: &[],
    },
    Spec {
        verb: "fence",
        usage: "reconcile [list [SUMMON] [--all | --pending] | apply KEY | clear KEY] [--json]",
        flags: &["--all", "--pending", "--json"],
        examples: &["summonr fence list", "summonr reconcile list --pending --json"],
        data: &[("[]", "fences: {summon, step, operation, state}")],
        exits: &[],
    },
    Spec {
        verb: "pool",
        usage: "pools [list | draws [POOL] | kill NAME [--presence PATH]] [--json]",
        flags: &["--presence", "--json"],
        examples: &[
            "summonr pools list --json",
            "summonr pool draws",
            "summonr pools draws compute --json",
            "summonr pool kill compute",
            "summonr pools kill compute --presence ./id_ed25519_sk --json",
        ],
        data: &[
            ("[]", "list: configured pools with budget, spent, reserved, remaining, shadow_cost_microusd and watermarks; draws: recorded pool draws"),
            ("pool", "kill: the pool permanently stopped"),
            ("killed", "kill: true"),
        ],
        exits: &[(3, "kill: no such spending pool in config.yaml")],
    },
    Spec {
        verb: "satchel",
        usage: "tools [REAGENT | REAGENT.TOOL] [--full] [--json]",
        flags: &["--full", "--json"],
        examples: &[
            "summonr tools",
            "summonr tools file",
            "summonr tools file.list --json",
        ],
        data: &[("[]", "reagents and their tools, with effect, description, and input/output JSON Schemas when filtered or --full")],
        exits: &[(3, "unknown reagent or tool")],
    },
    Spec {
        verb: "core",
        usage: "core [status | stop | restart | migrate] [--json]",
        flags: &["--json"],
        examples: &["summonr core status --json", "summonr --home ./lab core status --json"],
        data: &[
            ("running", "whether a core answers"),
            ("home", "the home directory in use, or null for the XDG layout"),
            ("config_path", "the config.yaml the core reads"),
            ("config_loaded", "whether config.yaml loaded (false: defaults or failed to parse)"),
            ("config_valid", "when not running, whether config.yaml parses cleanly"),
            ("config_error", "when not running and config.yaml failed to parse, the parse error; otherwise null"),
            ("ollama_url", "the effective Ollama URL, or null when config.yaml failed to parse"),
            ("resident", "models kept loaded across runs (never unloaded)"),
            ("pid", "the core's process id, when running"),
        ],
        exits: &[(8, "the core is unavailable")],
    },
    Spec {
        verb: "doctor",
        usage: "doctor [--bin-dir DIR] [--json]",
        flags: &["--bin-dir", "--json"],
        examples: &["summonr doctor", "summonr doctor --json"],
        data: &[
            ("canonical", "the one path every copy should resolve to"),
            ("running", "this binary: path, sha256 and build"),
            ("sites", "every place that names a summonr: PATH entries, systemd units (user and system), MCP client configs"),
            ("binaries", "each distinct file those sites resolve to, with sha256 and the build read from its bytes"),
            ("problems", "drift found: differing copies, sites not on the canonical path, processes running a replaced binary"),
        ],
        exits: &[(12, "drifted: copies differ or do not resolve to the canonical binary")],
    },
    Spec {
        verb: "self-install",
        usage: "self-install [--dev] [--repo PATH] [--bin-dir DIR] [--allow-downgrade] [--force-unknown-schema] [--dry-run] [--json] | self-install --system --sha256 HEX [--bin-dir DIR] [--dev] [--allow-downgrade] [--force-unknown-schema] [--dry-run]",
        flags: &["--dev", "--repo", "--bin-dir", "--system", "--sha256", "--allow-downgrade", "--force-unknown-schema", "--dry-run", "--json"],
        examples: &[
            "cargo build --release --locked -j 4 && ./target/release/summonr self-install",
            "./target/release/summonr self-install --dry-run",
        ],
        data: &[
            ("binary", "the binary being installed, its sha256 and build"),
            ("canonical", "the canonical path and whether it already holds this binary"),
            ("steps", "what was done, or with --dry-run what would be done"),
            ("root_commands", "exact commands the owner must run as root, in order"),
        ],
        exits: &[(2, "refused: dirty tree, not a tagged master commit, hash mismatch, unsafe path"), (5, "refused: a state database is newer than this binary or its schema cannot be read, or the installed binary is a newer version")],
    },
    Spec {
        verb: "mcp",
        usage: "mcp [stdio | http ADDR:PORT] [--name FAMILIAR] [--via PEER] [--socket PATH]",
        flags: &["--name", "--via", "--socket"],
        examples: &["summonr mcp --name codex", "summonr mcp --socket /run/summonr-agents/agent.sock", "summonr mcp --home ./lab"],
        data: &[],
        exits: &[(4, "the familiar cannot sign")],
    },
    Spec {
        verb: "verify",
        usage: "verify [FILE | MARK] [--key K] [--tsa-ca F] [--json]",
        flags: &["--key", "--tsa-ca", "--json"],
        examples: &[
            "summonr verify",
            "summonr verify slice.json --key ed25519:...",
            "summonr verify --json",
        ],
        data: &[
            ("ok", "true when every receipt and chain link verifies"),
            ("checked", "number of epitaphs checked"),
            ("problem", "first integrity problem found, or null"),
        ],
        exits: &[(15, "verification failed: chain, signature, or fingerprint mismatch")],
    },
    Spec {
        verb: "key",
        usage: "key new FILE | key init-root FILE | key sign-grant ROOT_KEY FAMILIAR PUBKEY [--json]",
        flags: &["--arg", "--json"],
        examples: &[
            "summonr key new ./alice.key",
            "summonr key new ./alice.key --json",
            "summonr key init-root ./root.key",
        ],
        data: &[
            ("key_file", "path written with mode 0600"),
            ("key", "Ed25519 public key (ed25519:…)"),
            ("id", "SHA-256 hex key id"),
            ("fingerprint", "grouped key id for comparing by eye"),
        ],
        exits: &[(5, "key file already exists")],
    },
    Spec {
        verb: "org",
        usage: "org init --key K | org charter summoner|familiar NAME --key K --parent P (--scope FILE | --template T) --custody C --signing KEYFILE [--expires DUR] [--seq N] | org admit FILE | org activate | org tree | org show NAME [--json]",
        flags: &["--key", "--parent", "--scope", "--template", "--custody", "--signing", "--expires", "--seq", "--json"],
        examples: &[
            "summonr org init --key ed25519:AAA --json",
            "summonr org charter summoner kash --key ed25519:BBB --parent root --template admin --custody device --signing root.key",
            "summonr org charter familiar codex key ed25519:CCC parent kash scope codex.json custody hosted signing kash.key",
            "summonr org admit ./kash.charter.json --json",
            "summonr org activate --json",
            "summonr org tree",
            "summonr org show kash --json",
        ],
        data: &[
            ("status", "pending or active (init / activate)"),
            ("nodes", "tree nodes with name, kind, parent, custody, scope, seq, hash (tree)"),
            ("chain", "charter chain from principal to top-level summoner (show)"),
        ],
        exits: &[(4, "signature or scope not authorized"), (5, "stale seq or key conflict")],
    },
    Spec {
        verb: "help",
        usage: "help [COMMAND | all | --all] [--json]",
        flags: &["--json"],
        examples: &["summonr help run --json", "summonr run --help"],
        data: &[("command", "with COMMAND: this descriptor"), ("commands", "without: every command")],
        exits: &[],
    },
];

/// Exit codes every command can return.
const COMMON_EXITS: &[(i32, &str)] = &[
    (0, "success"),
    (1, "unexpected error"),
    (2, "invalid: bad syntax, ritual or input"),
    (3, "not found"),
    (4, "not authorized"),
    (5, "conflict"),
    (8, "the core is unavailable"),
];

/// Flags any command accepts.
const GLOBAL_FLAGS: &[(&str, &str)] = &[
    ("--help", "Show this command's help (with --json, as a descriptor)"),
    ("--home PATH", "Use PATH as the Summonr home, as SUMMONR_HOME=PATH would (and over it); anywhere on the line"),
];

fn spec(verb: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.verb == verb)
}

fn verb_row(verb: &str) -> Option<&'static grammar::VerbDef> {
    grammar::verb_def(verb)
}

/// The clause rows for a command's flags, in its order.
fn clause_rows(flags: &[&str]) -> Vec<&'static grammar::ClauseDef> {
    flags
        .iter()
        .filter_map(|f| {
            let bare = f.strip_prefix("--")?;
            grammar::CLAUSE_DEFS
                .iter()
                .find(|c| c.is_documented() && c.flag == Some(bare))
        })
        .collect()
}

/// Resolved metadata view for one command, rendered either as JSON or as text.
pub(crate) struct CommandHelp {
    command: &'static str,
    aliases: Vec<&'static str>,
    summary: &'static str,
    usage: String,
    rows: Vec<&'static grammar::ClauseDef>,
    examples: &'static [&'static str],
    exit_codes: std::collections::BTreeMap<i32, &'static str>,
    data: &'static [(&'static str, &'static str)],
}

/// Resolve one command's help metadata (by canonical verb).
pub(crate) fn resolve(verb: &str) -> Option<CommandHelp> {
    let verb_def = verb_row(verb)?;
    let sp = spec(verb);
    let rows = clause_rows(sp.map(|s| s.flags).unwrap_or(&["--json"]));
    let mut exit_codes: std::collections::BTreeMap<i32, &'static str> = COMMON_EXITS.iter().copied().collect();
    for (code, why) in sp.map(|s| s.exits).unwrap_or_default() {
        exit_codes.insert(*code, why);
    }
    let command = if verb_def.plain.is_empty() { verb_def.ritual } else { verb_def.plain };
    let aliases = [verb_def.ritual, verb_def.plain]
        .into_iter()
        .filter(|a| !a.is_empty() && *a != command)
        .collect();
    let usage = format!(
        "summonr {}",
        sp.map(|s| s.usage.to_string())
            .unwrap_or_else(|| format!(
                "{command}{} [--json]",
                if verb_def.target.takes_target() { " TARGET" } else { "" }
            ))
    );
    Some(CommandHelp {
        command,
        aliases,
        summary: verb_def.summary,
        usage,
        rows,
        examples: sp.map(|s| s.examples).unwrap_or_default(),
        exit_codes,
        data: sp.map(|s| s.data).unwrap_or_default(),
    })
}

impl CommandHelp {
    /// Render the machine-readable JSON descriptor.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "command": self.command,
            "aliases": self.aliases,
            "summary": self.summary,
            "usage": self.usage,
            "flags": self.rows.iter().map(|c| json!({"flag": c.help_flag_doc(), "keyword": c.kw_doc, "meaning": c.meaning}))
                .chain(GLOBAL_FLAGS.iter().map(|(flag, meaning)| json!({"flag": flag, "keyword": null, "meaning": meaning, "global": true})))
                .collect::<Vec<_>>(),
            "clauses": self.rows.iter().map(|c| c.kw_doc).collect::<Vec<_>>(),
            "examples": self.examples,
            "exit_codes": self.exit_codes.iter().map(|(c, why)| (c.to_string(), json!(why))).collect::<serde_json::Map<_, _>>(),
            "data_shape": (!self.data.is_empty()).then(|| {
                self.data.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>()
            }),
            "envelope": {
                "ok": "transport status: the request was understood and answered. A run that failed still has ok: true",
                "outcome": "the run's verdict: data.outcome on run --wait, wait and record; passed or failed on drill; null on every other command and on a run not waited on",
                "data": "the reply, shaped as data_shape",
                "error": "on ok: false, {code, message}. CLI syntax errors may include a zero-based arg_index",
            },
        })
    }

    /// Render the human help as lines.
    pub(crate) fn render_text(&self, style: Style) -> Vec<String> {
        let mut out = vec![format!("summonr {} — {}", self.command, self.summary)];
        if !self.aliases.is_empty() {
            out.push(format!("  also: {}", self.aliases.join(", ")));
        }
        out.push(String::new());
        out.push(format!("usage: {}", self.usage));
        out.push(String::new());
        out.push("flags:".into());
        for c in &self.rows {
            let flag = c.help_flag_doc();
            let (lead, other) = match style {
                Style::Keyword => (c.kw_doc, flag),
                Style::Flag => (flag, c.kw_doc),
            };
            out.push(format!("  {lead:<22} {other:<20} {}", c.meaning));
        }
        for (flag, meaning) in GLOBAL_FLAGS {
            out.push(format!("  {flag:<22} {:<20} {meaning}", ""));
        }
        if !self.examples.is_empty() {
            out.push(String::new());
            out.push("examples:".into());
            out.extend(self.examples.iter().map(|e| format!("  {e}")));
        }
        if self.command == "cases" {
            out.push(String::new());
            out.push("drill file template:".into());
            for line in [
                "  drill: my-cases",
                "  ritual: my-ritual",
                "  cases:",
                "    - id: happy-path",
                "      inputs: { file: example.txt }",
                "      model:",
                "        propose:                 # step id -> list of scripted JSON replies",
                "          - { ok: true }",
                "      expect:",
                "        outcome: returned        # or: abstained, held, failed, invalid",
                "        result: { ok: true }",
            ] {
                out.push(line.into());
            }
        }
        out.push(String::new());
        out.push("exit codes:".into());
        for (code, why) in &self.exit_codes {
            out.push(format!("  {code:>3}  {why}"));
        }
        out.push(String::new());
        out.push("With --json, `ok` is transport status (a failed run is ok: true); the run's verdict is the envelope's top-level `outcome`.".into());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(verb: &str) -> Option<Value> {
        resolve(verb).map(|v| v.to_json())
    }

    fn text(verb: &str, style: Style) -> Option<Vec<String>> {
        resolve(verb).map(|v| v.render_text(style))
    }

    fn args(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    #[test]
    fn every_command_and_alias_takes_help() {
        for v in grammar::VERBS {
            for name in [v.ritual, v.plain].into_iter().filter(|n| !n.is_empty()) {
                for flag in ["--help", "-h"] {
                    let op = grammar::parse(&args(&format!("{name} {flag}"))).unwrap_or_else(|e| panic!("{name} {flag}: {e}"));
                    assert!(op.help, "{name} {flag}");
                }
                // After a target and other clauses too.
                let op = grammar::parse(&args(&format!("{name} x --json --help"))).unwrap();
                assert!(op.help && op.json, "{name}");
                let d = descriptor(&op.verb).unwrap_or_else(|| panic!("no descriptor for {}", op.verb));
                for key in ["command", "aliases", "summary", "flags", "clauses", "exit_codes", "data_shape", "usage"] {
                    assert!(d.get(key).is_some(), "{name}: {key}");
                }
            }
        }
        // A flag that is otherwise invalid does not hide the help.
        assert!(grammar::parse(&args("run r --bogus --help")).unwrap().help);
        // `help CMD` names a command by either spelling.
        let op = grammar::parse(&args("help run --json")).unwrap();
        assert_eq!((op.verb.as_str(), op.positionals.as_slice()), ("help", &["run".to_string()][..]));
    }

    #[test]
    fn ritual_and_flag_examples_round_trip() {
        for verb in ["familiar", "invoke", "summon", "inscribe", "pool"] {
            for example in spec(verb).unwrap().examples {
                let words = args(example.strip_prefix("summonr ").unwrap());
                let operation = grammar::parse(&words).unwrap_or_else(|e| panic!("{example}: {e}"));
                assert_eq!(operation.verb, verb);
                for style in [Style::Keyword, Style::Flag] {
                    let rendered = grammar::render(&operation, style);
                    assert_eq!(grammar::parse(&rendered).unwrap(), operation, "{example}");
                }
            }
        }
    }

    #[test]
    fn descriptors_name_real_flags_and_exit_codes() {
        for s in SPECS {
            assert!(verb_row(s.verb).is_some(), "{} is not a command", s.verb);
            for f in s.flags {
                assert!(
                    clause_rows(&[f]).len() == 1,
                    "{}: `{f}` is not in grammar::CLAUSE_DEFS",
                    s.verb
                );
            }
        }
        let run = descriptor("invoke").unwrap();
        assert_eq!(run["command"], "run");
        assert_eq!(run["aliases"], json!(["invoke"]));
        assert!(run["flags"].as_array().unwrap().iter().any(|f| f["flag"] == "--model M" && f["keyword"] == "through M"));
        assert!(run["clauses"].as_array().unwrap().contains(&json!("given k=v ...")));
        assert_eq!(run["exit_codes"]["7"], "--timeout passed; the summon is still running");
        assert!(run["data_shape"]["outcome"].as_str().unwrap().contains("verdict"));
        let drill = descriptor("drill").unwrap();
        assert!(drill["flags"].as_array().unwrap().iter().any(|f| f["flag"] == "--arg k=v ..." && f["keyword"] == "given k=v ..."));
        let drill_text = text("drill", Style::Flag).unwrap().join("\n");
        assert!(drill_text.contains("--arg k=v"), "{drill_text}");
        assert!(drill_text.contains("drill file template:") && drill_text.contains("ritual: my-ritual"), "{drill_text}");
        assert_eq!(descriptor("drill").unwrap()["exit_codes"]["14"], "one or more cases failed");
        // A command without its own spec still has a usable descriptor.
        let d = descriptor("identity").unwrap();
        assert_eq!(d["command"], "whoami");
        assert!(d["data_shape"].is_null());
        assert!(text("grant", Style::Flag).unwrap().iter().any(|l| l.contains("--under DIR")));
        assert!(descriptor("nope").is_none());
    }

    #[test]
    fn verify_help_lists_key_and_exit_15() {
        let d = descriptor("verify").unwrap();
        assert!(
            d["flags"].as_array().unwrap().iter().any(|f| f["flag"] == "--key K"),
            "verify descriptor missing --key: {d}"
        );
        assert!(
            d["exit_codes"].get("15").is_some(),
            "verify descriptor missing exit 15: {d}"
        );
        let lines = text("verify", Style::Flag).unwrap().join("\n");
        assert!(lines.contains("--key K"), "{lines}");
        assert!(lines.contains("15"), "{lines}");
    }

    #[test]
    fn help_reflects_petition_through_reliquary_ritual_assay_drift_and_run_strict() {
        let pet = descriptor("petition").unwrap();
        assert!(
            pet["usage"].as_str().unwrap().contains("--all --through ID"),
            "{pet}"
        );
        assert!(
            pet["flags"].as_array().unwrap().iter().any(|f| f["flag"] == "--through ID"),
            "{pet}"
        );

        let rel = descriptor("reliquary").unwrap();
        assert!(
            rel["usage"].as_str().unwrap().contains("registry publish RITUAL"),
            "{rel}"
        );

        let assay = descriptor("assay").unwrap();
        assert!(assay["data_shape"].get("drift.verdict").is_some(), "{assay}");
        assert!(assay["data_shape"].get("verdict").is_none(), "{assay}");

        let run = descriptor("invoke").unwrap();
        assert!(
            run["flags"].as_array().unwrap().iter().any(|f| f["flag"] == "--strict"),
            "{run}"
        );
        assert!(run["exit_codes"].get("12").is_some(), "{run}");
        assert!(
            run["data_shape"]["outcome"].as_str().unwrap().contains("drifted"),
            "{run}"
        );
    }

    #[test]
    fn pool_help_lists_subcommands_and_existing_flags() {
        let d = descriptor("pool").unwrap();
        let usage = d["usage"].as_str().unwrap();
        for sub in ["list", "draws [POOL]", "kill NAME"] {
            assert!(usage.contains(sub), "pool usage missing `{sub}`: {usage}");
        }
        let flags = d["flags"].as_array().unwrap();
        for expected in ["--presence PATH", "--json"] {
            assert!(
                flags.iter().any(|f| f["flag"] == expected),
                "pool help missing `{expected}`: {d}"
            );
        }
        assert_eq!(
            flags.iter().filter(|f| f["global"] != true).count(),
            2,
            "pool help should list only existing non-global flags (--presence, --json): {d}"
        );
        let flag_text = text("pool", Style::Flag).unwrap().join("\n");
        assert!(flag_text.contains("draws [POOL]") && flag_text.contains("kill NAME"), "{flag_text}");
        assert!(flag_text.contains("--presence PATH"), "{flag_text}");
        let kw_text = text("pool", Style::Keyword).unwrap().join("\n");
        assert!(kw_text.contains("presence PATH"), "{kw_text}");
    }

    #[test]
    fn no_help_example_runs_sudo_on_a_build_tree_binary() {
        for spec in SPECS {
            for ex in spec.examples {
                assert!(
                    !(ex.contains("sudo ") && (ex.contains("./target/") || ex.contains("target/release/") || ex.contains("target/debug/"))),
                    "help example for `{}` must never advise sudo on a build-tree binary: {ex}",
                    spec.verb
                );
            }
        }
    }
}
