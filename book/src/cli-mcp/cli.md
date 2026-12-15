# CLI reference

> *As the Wheel of Time turns, places wear many names. Men wear many names, many faces. Different faces, but always the same man. Yet no one knows the Great Pattern the Wheel weaves, or even the Pattern of an Age. We can only watch, and study, and hope.*
>
> — Robert Jordan, *The Eye of the World*

Every Summonr command accepts two spellings: **keyword form** (`invoke tidy-note given name=monday.md`) and **plain/flag form** (`run tidy-note --arg name=monday.md`). Set `style: flag` or `style: keyword` in `config.yaml` to choose which spelling appears in help and suggestions.

Run `summonr help --json` or `summonr <command> --help --json` for machine-readable descriptors.

## Commands (generated from `summonr help --json`)

| Plain / flag spelling | Keyword spelling | Meaning |
| --- | --- | --- |
| `compile` | `validate` | Check a ritual file offline and return its compiled contract |
| `run` | `invoke` | Execute a saved ritual or a ritual file |
| `run RITUAL --dry-run` | `rehearse` | Validate and preview an invocation without executing it |
| `save` | `inscribe` | Save a ritual file (or live session) as a new versioned ritual |
| `unsave` | `efface` | Remove a saved ritual, or one version of it; its runs stay in history |
| `session` | `summon` | Open an interactive summon session (or `list` / `close ID`) |
| `system` | `soul` | Set or inspect the system prompt of a live summon session |
| `attach` | `bind` | Attach a file or text binding to a live summon session |
| `configure` | `imbue` | Set model settings or mana limits on a live summon session |
| `ask` | `bid` | Send a bounded prompt turn to a live summon session |
| `forget` | `lethe` | Trim or clear conversation turns from a live summon session |
| `experiment` | `sweep` | Run a parameter sweep over models, settings, or cases |
| `score` | `judge` | Score an experiment's trials against expected outputs or a touchstone |
| `rank` | `weigh` | Rank variants in an experiment or compare two experiments |
| `reconcile` | `fence` | Review and resolve interrupted external writes |
| `rituals` | `grimoire` | List saved rituals; `read NAME` shows one |
| `allow` | `grant` | Give a ritual standing permission to use selected tools within a scope until revoked |
| `disallow` | `revoke` | Withdraw matching authority |
| `list` | `circle` | List active summons |
| `queue` | `job` | Coordinate shared work and its results |
| `registry` | `reliquary` | Publish and install signed ritual packs |
| `workflow` | `rite` | Run multi-stage rites with gates and assumptions |
| — | `audit` | Inspect or verify the tamper-evident administrative audit log |
| — | `operator` | Manage RBAC operator keys and roles: new, add, list, revoke |
| — | `org` | Signed org tree: init, charter, admit, activate, tree, show |
| — | `rbac` | Manage RBAC roles, reagent permissions, and actor bindings |
| `wait` | `await` | Block until a summon ends |
| `stop` | `banish` | Request graceful termination of a summon |
| `resume` | `revive` | Resume an exhausted, cancelled, or interrupted summon from its last checkpoint |
| — | `recast` | Branch from an earlier checkpoint of an ended summon: RUN STEP |
| `tail` | `follow` | Follow a summon's live events until it ends |
| — | `key` | Manage keys: new FILE, init-root FILE, sign-grant ... |
| — | `demo` | Draft release notes with a model or replay a recorded run offline |
| `launch` | `possess` | Run an agent CLI as a familiar's mapped OS user (`NAME -- CMD`), or `list` / `end ID` / `check [NAME]` possessions |
| `history` | `graveyard` | List ended summons |
| `receipt` | `epitaph` | A run's signed epitaph: RUN, RUN reveal PART, or export FROM TO FILE |
| — | `chain` | This core's epitaph chain: show the head, or `chain mark` to print a shareable mark |
| — | `witness` | Witnessing: PEER to submit this chain, accept NAME key K, list, drop NAME, tsa URL |
| — | `presence` | Manage hardware-key owner presence: enroll, status, remove, reset |
| — | `verify` | Check this chain, a chain mark, or an exported or revealed file |
| `serve-signed` | `listen` | Accept signed requests from other devices: listen ADDRESS:PORT |
| `whoami` | `identity` | Show this core's public key and fingerprint |
| `record` | `elegy` | Read one summon's complete record |
| `logs` | `ledger` | Read one summon's chronological events |
| `test` | `assay` | Run an assay set; record a baseline or check drift |
| `cases` | `drill` | Run scripted drill cases with optional input overrides for every case; writes are simulated |
| `probe` | `attune` | Probe a model's declared provider capabilities |
| `tools` | `satchel` | List available reagents and their tools |
| `agent` | `familiar` | Manage signing identities and their grants for rituals, pacts, and provider probes |
| `peers` | `peer` | Pinned remote cores: add NAME url URL key K, list, remove NAME |
| `pools` | `pool` | Spending pools from config.yaml: list, draws, and kill |
| `contract` | `pact` | Manage and call agent-to-agent contracts |
| `approval` | `petition` | Review held actions and requests for standing permission. Permit or deny by ID or all; emend (correct) to deny with the right answer |
| `proposal` | `offering` | Review proposed rituals: list, show ID (review and exact definition), accept ID, reject ID |
| `dataset export FILE` | `exhume FILE` | Export ended runs' model steps and labelled model-free runs as [local JSONL](../schools/necromancy/dataset.md) (`--ritual`, `--since`, `--until`, `--outcome`, `--fingerprints-only`, `--replace`) |
| `sample` | `glean` | Sample real runs of a ritual as unlabeled assay cases |
| — | `checker` | Offline code-change checkers: read a unified diff as data and print a flag, clear or unknown verdict ([below](#code-change-checkers)) |
| — | `mcp` | Serve rituals to other agents over MCP: `mcp` (stdio) or `mcp http ADDR` |
| — | `core` | Run the core; `core status` checks it; `core stop` ends it; `core restart` reloads it |
| — | `help` | Show this help |
| — | `version` | Print the version |

## Code-change checkers

`summonr checker` scores a change without a core, a grant, a network or a model. It reads a unified diff as data (it is never applied) and scans its added lines. Test code is scanned like any other, and a hit in it is `unknown`, never clear.

```bash
summonr checker bug-scan change.diff
summonr checker bug-scan-tuned --arg-file diff_patch=change.diff --repo ./parent
summonr checker list --json
```

It prints one JSON object, not an envelope, and its exit code always agrees with the verdict:

```json
{"checker": "bug-scan-tuned", "verdict": "flag", "findings": [{"file": "src/a.rs", "line": 2, "rule": "rust.silent_swallow.parse_ok", "message": "parse error silently dropped"}], "reasons": [], "timing_ms": 1}
```

| Exit | Verdict | Meaning |
| --- | --- | --- |
| 0 | `clear` | Every added code line was scanned and no rule fired (a change with no code, such as docs only, is clear) |
| 1 | `flag` | At least one rule fired |
| 3 | `unknown` | The change could not be judged: code in a language with no rules, a binary patch on a code file, code that arrives without added lines to read (a copy or rename into code from another language or from non-code, a rename below 100% with no hunks, a symlink named like code), code brought in by another route, source the language reads differently from the rules, a hit in test code, a malformed or laundered diff, or an input over a cap. `reasons` names which. Unknown is never clear |
| 2 | — | Usage error; nothing is printed on stdout |

- **Checkers.** `bug-scan` has the original sweep's rules (unwrap and expect, unsafe blocks and functions, narrowing casts, range indexing) with Python equivalents. `bug-scan-tuned` has the tuned, severity-ranked Rust rules with Python equivalents, plus diff-native rules: removed error or validation paths, invisible, bidirectional or mixed-script characters, and review claims planted in the change. Both cover Rust and Python and run on tree-sitter syntax nodes of the complete post-change file. Any `ERROR` or `MISSING` node overlapping or enclosing an added line is `unknown` (`parse_error`). `checker list --json` lists every rule id.
- **Full context or unknown.** A `clear` verdict requires the complete post-change text of every touched code file, either reconstructed in memory from the parent tree (`--repo DIR`) by exact hunk application (at old-start, exact context, no offset, no fuzz) or directly from a new file (`--- /dev/null` with a single `-0,0 +1,N` hunk). With no `--repo`, any edit to an existing code file is `unknown` (`context_missing`); a new file can still clear without `--repo`.
- **Strict sections.** Each file section must run `diff --git`, extended headers, `---`, `+++`, then hunks. A line out of place (a second `+++`, an extended header after the hunks, text between `+++` and the first `@@`) is `unknown`, and so is a section whose names disagree once `a/` and `b/` are stripped; only `/dev/null` and an explicit rename or copy pair may differ. The `@@` section text is never read as code. A `\ No newline at end of file` marker is legal only right after the last line of its side. Mode headers must be well formed and agree with each other; a symlink mode never exempts a section from the scan. A new file (`--- /dev/null`) must be exactly one `-0,0 +1,N` hunk. Outside sections, only commit-message text before the first one (or after an mbox `From ` line), blank lines, separators and a `-- ` signature may appear, and a line GNU `patch` would read as a normal-diff, ed or context-diff hunk is `unknown` anywhere outside a section. Before the first section, a line that starts a patch once leading blanks, tabs and `X` are trimmed (`--- `, `+++ `, `@@`, `*** `, `Index:`, a normal-diff command) is `unknown` (`unsupported_format`), as is a mail `Content-Transfer-Encoding` other than 7bit, 8bit or binary, or a `Content-Type` other than text/plain in UTF-8 or US-ASCII.
- **Test code.** An exemption never makes a change clear: test code is scanned, and a hit in it is `unknown` (`test_path_hit`). In Rust, test code is only a required `#[cfg(test)]` / `#[cfg(all(test, ...))]` or `#[test]` item resolved from the post-image syntax tree, a crate-level `tests/`, `benches/` or `examples/` directory, or a module under `src/` declared under `#[cfg(test)]` in its parent module's post-image syntax tree. For Python, `bug-scan-tuned` treats only `test_*.py` or `*_test.py` under a top-level `tests/` or `test/` as test files; `conftest.py` is scanned as code, and a path appliers refuse is `unknown` (`invalid_path`) and never a test path.
- **Code by another route.** `#[path]`, `#[r#path]`, `include!`, `include_str!` and `include_bytes!` (including inside `cfg_attr`, `macro_rules!` bodies, `use` declarations, and parent-tree files) give `unknown` (`code_include`) unless the target is a new `.rs` file whose entire post-image was scanned in this diff (at top-level for `#[path]`). Workspace macro definitions and unpinned external macros on touched lines give `unknown` (`macro_unverified`); pinned registry/git macros in the blob-verified `Cargo.lock` still scan their arguments for hazards and file/directory path routes (`code_include`). Any change to build, startup, lockfile, gitlink (`160000`), or compiled artefact files (`Cargo.toml`, `Cargo.lock`, `.cargo/config*`, `build.rs`, `rust-toolchain*`, `pyproject.toml`, `setup.py`, `setup.cfg`, `*.pth`, `sitecustomize`, `usercustomize`, `.pyc`/`.pyo`/`.so`/`.pyd`/`.dylib`/`.dll`/`.rlib`/`.a`) gives `unknown` (`code_include`). Non-code edits scan the parent tree's `.rs` files and Python packages/namespaces for routes (`code_include` on a proven literal route; `code_reach_unproven` if reach cannot be ruled out or rootless).
- **Source read differently.** Any post-image starting with `#!` (after an optional BOM) gives `unknown` (`parse_error`). Any bare CR (`\r` not followed by `\n`) in a code post-image gives `unknown` (`encoding_unverified`). Python splits lines 1–2 on `\r\n`, `\r` and `\n`, normalises PEP 263 cookies per CPython, and accepts only no cookie, `utf-8`/`utf-8-*`, `utf8`, or `ascii`; anything else (including `latin-1` and `iso-8859-1`) gives `unknown` (`python_source_encoding`). Non-ASCII identifiers in Python code give `unknown` (`python_non_ascii_code`). Rust `c""`/`cr#""#` literals require Cargo edition `>= 2021` across every target that can compile the file, else `unknown` (`parse_error`).
- **Findings** carry a file, a new-side line number, a rule id and a fixed message, never the added text. A header path that is absolute, contains `..` or `.git`, or has control, format, separator or invisible characters is scanned as data under a label such as `unsafe-path-3`; so is a path over 256 bytes.
- **`--repo DIR`** is optional, read-only context naming **the tree before the change** (the parent tree; generate diffs with `git diff --full-index`). Every component of `--repo` is checked with `symlink_metadata` before canonicalising; any symlinked component gives `unknown` (`root_not_parent`). Every existing file and rename/copy source needs an `index <old>..<new>` line with a full or `>= 12`-hex old id matching the parent file's git blob SHA-1, else `unknown` (`root_not_parent`). Each path may appear in at most one section (`duplicate_section`). Hunks apply in memory at exact old-start with exact context, no offset and no fuzz (`patch_does_not_apply`).
- **Caps.** At most 8 MiB of diff, 32 KiB per line, 5,000 files, 200,000 added lines, hunk numbers up to 10^9, 2 MiB per post-image, 32 MiB of `--repo` context in all, 5 seconds per tree-sitter parse, and 30 seconds per scan. Past a cap the verdict is `unknown`, and an internal fault is `unknown` too.
- **Not code checkers.** `transmutation-gate` (its inputs are tune statistics, not a diff) and `pool-kill` (it stops a spending pool) are listed under `not_a_code_checker`; naming one is a usage error, so a yardstick reports them as not applicable instead of scoring them.

The same scan is the pure operation [`data.scan_diff`](../language/data.md), used by the `bug-scan` and `bug-scan-tuned` rituals in `rituals/repo/`. They take `diff_patch` and need no grant.

## Latest run and run ID prefixes

Use `last` in place of a run ID with `record`, `ledger` (or `logs`), and `epitaph`. It selects the most recent ended top-level run shown by `summonr history`.

Wherever a run ID is taken (`record`, `elegy`, `logs`, `follow`, `epitaph`, `stop`/`banish`, `resume`/`revive`, `recast`, `history --children`/`--before`, `fence`, `petition`), you may pass any unique prefix of at least 8 hex characters, with or without `s-` (for example `s-f2c009d4` or `f2c009d4`). If a prefix matches more than one visible run, Summonr refuses and lists the matching candidates rather than guessing.

## Effect fences

`summonr fence list` shows failed or uncertain writes that need attention, newest first. Use `summonr fence list all` or `summonr reconcile list --all` for history. JSON output shows history by default. Use `summonr reconcile list --pending --json` for the filtered list.

## Standing grants

Use `summonr allow list [RITUAL] --json` or `summonr grant list [RITUAL] returning json` to inspect the stored bindings. Each entry has a ritual, reagent, action, `on` and `into` scopes, and the bound content hash. `suspended` is relative to the latest version, and `familiars` lists the current invocation assignments for that ritual.

`summonr allow check [RITUAL] [--arg k=v ...] [--arg-file k=PATH ...] --json` (keyword: `grant check RITUAL given k=v`) reports whether a ritual, and every child it calls, holds the authority it declares. The inputs are given as for `run`. A requirement scoped by an input (`on: {root: "${inputs.root}"}`) is rendered with them exactly as run admission renders it, so the check and the run agree. Without inputs it is never counted as granted. The JSON data is:

- `ready`: `true` only when every requirement is known to be covered. It is `false` when something is missing and also when the answer depends on inputs that were not given.
- `depends_on_inputs`: `true` when nothing is known to be missing but some requirement scoped by an input is covered for some inputs only. Check again with `--arg`.
- `rituals[]`: one entry per ritual, with `ritual`, `version` and `called_by` (`null` for the ritual checked).
  - `missing` and `grant_commands`: requirements no grant of the ritual's own covers, and the `summonr allow` command for each. Without inputs, a requirement scoped by an input is missing when no grant could cover it for any input. Its command names the input as a placeholder to fill in, for example `--on root=<inputs.root>`.
  - `depends_on_inputs`: requirements scoped by an input that the ritual's grants cover for some inputs only.
  - `scoped_by_inputs`: the requirements (`reagent.action`) that could not be rendered because inputs were not given.
  - `under_caller` (children only): `{missing, depends_on_inputs}`. The runtime hands a child its caller's grants, narrowed to the child's requirements as rendered with the inputs it is passed. This is what the child lacks there. A child input computed during the run (a step output or a loop item) cannot be known in advance, so it shows as `depends_on_inputs`. A child's own `missing` matters only if it is invoked directly.

`summonr allow RITUAL --confirm` reviews suspended grants, and `--confirm --hash H` confirms them. The outcome line (`Confirmed …` or `Review only — nothing approved yet.`) is always printed last, below any diff. Diffs longer than 40 lines are omitted by default with a note; pass `--diff` (keyword `diff`) to print the full diff. With JSON output, `approved: false` indicates that the review made no approval.

## Removing saved rituals

`summonr unsave RITUAL` (`efface RITUAL`) removes every saved version of a ritual; `--version N` (`version N`) removes one. It is an owner act, recorded in the audit log as `ritual.remove`.

```bash
summonr unsave inbox-triage --version 2
summonr efface inbox-triage returning json
```

- **Refused (exit `5`)** while a run of a removed version is in flight, while another saved ritual pins it as a child (the message names each caller; efface those first), or while a pact in force on this core pins its hash.
- **Goes with it:** grants bound to content no remaining version has; and, once no version remains, familiar allowances for the name.
- **Kept:** run records, events, epitaphs and the audit log. `history`, `record` and `receipt` still show past runs, and `verify` still passes. `resume` and `recast` of those runs need the definition and fail with exit `3`.
- **Numbers are never reused.** Removing v3 leaves v2 latest, and the next save is v4. A removed name cannot be claimed by an accepted proposal; the owner can still `save` it.
- Queued jobs and rite stages that still name the removed version are listed in `warnings`.
- Removing a ritual only withdraws capability, so it is open to the owner's socket like `disallow` and never needs [owner presence](../schools/abjuration/presence.md). Familiars and agents cannot call it.

## Global flags

| Flag | Keyword form | Effect |
| --- | --- | --- |
| `--json` | `returning json` | Print one machine-readable JSON envelope |
| `--home PATH` | — | Override `SUMMONR_HOME` for this invocation (accepted anywhere on the line) |
| `--help` | — | Print command help (with `--json`, returns a structured descriptor) |

## JSON envelope

Every command with `--json` returns one JSON object on stdout:

```json
{
  "schema_version": 1,
  "ok": true,
  "outcome": "returned",
  "data": {},
  "error": null,
  "warnings": []
}
```

- `ok` reports transport/command acceptance (`true` even when a completed run ends `exhausted`, `invalid`, or `drifted`).
- `outcome` reports the run verdict when applicable (`returned`, `abstained`, `exhausted`, `invalid`, `drifted`, `failed`, `cancelled`, `unverified`, `interrupted`). Note that MCP run tools (`run_ritual`, `check_run`, `ritual_<name>`, …) do not use this envelope and report the combined running/verdict status under `state` instead of `outcome`; see [MCP reference](mcp.md#cli---json-vs-mcp-response-fields) for the full field mapping.
- When `ok` is `false`, `error` holds `{code, message}` (for example `not_authorized`, with `data.grant_commands` listing the exact `summonr allow` commands).

## Exit codes

See [Outcomes and exit codes](../language/outcomes.md) for the complete exit code table (`0`, `1`, `2`, `3`, `4`, `5`, `7`, `8`, `10`, `11`, `12`, `13`, `14`, `15`).
