# Commands and clauses

Summonr has two spellings for everything. The **keyword** spelling reads like a sentence; the **flag** spelling is conventional. Both parse to the same operation, and every clause has a paired test proving it.

```bash
summonr invoke inbox-triage given count=10 then return json within 5m
summonr run inbox-triage --arg count=10 --wait --json --timeout 5m
```

Scripts and agents should use the flag spelling with `--json`. `summonr help` lists everything in both spellings. Set `style: flag` in the config to have help and suggestions use flags.

## Commands

| Keyword | Flag | Does |
| --- | --- | --- |
| `invoke` | `run` | Execute a saved ritual, or a ritual file |
| `rehearse` | `run --dry-run` | Validate and preview an invocation, executing nothing |
| `inscribe` | `save` | Save a ritual file as a new version; given a directory, save every ritual in it (`*.yaml`, `*.yml`, not drills or rites) with children before the parents that call them, refusing a cycle before saving anything |
| `offering` | `proposal` | Review agent drafts with `list` and `show ID`. Use `accept ID` to save the reviewed ritual or `reject ID` to decline it. [Walkthrough](../guides/agents.md#let-an-agent-draft-a-ritual) |
| `grimoire` | `rituals` | List saved rituals; `grimoire read NAME` shows one |
| `grant` | `allow` | Authorize the current ritual content to use reagent tools within a scope. Use comma-separated tool names with `--select`. `allow check [RITUAL]` lists missing grants. `allow RITUAL --confirm` reviews suspended grants and shows what changed. Add `--hash H` with the reviewed hash to confirm. For a ritual named `check`, use the explicit flag in `allow check --confirm` |
| `revoke` | `disallow` | Withdraw matching authority |
| `circle` | `list` | List active summons |
| `console` | `shell` | Open the persistent command workbench |
| `scry` | `watch` | Open the observer |
| `follow RUN` | `tail RUN` | Stream live events for a summon until it ends |
| `job` | `queue` | Shared result work: `create FILE`, `work NAME`, `status NAME`, `item NAME ITEM`, `retry NAME ITEM` |
| `daemon` | `panel` | Open the daemon status panel |
| `await` | `wait` | Block until a summon ends |
| `banish` | `stop` | Ask a summon to stop; `stop --all` (`banish all`) asks every running summon in this home to stop |
| `revive` | `resume` | Resume an exhausted, cancelled, or interrupted summon from its last checkpoint |
| `recast RUN STEP` | | Re-run a summon from `STEP`, reusing earlier step outputs |
| `graveyard` | `history` | List ended summons; `children RUN` (`--children RUN`) lists one run's child summons, ended or not; add `recursive` (`--recursive`) for the whole tree of descendants, indented, with outcome, requests and tokens |
| `exhume FILE` | `dataset export FILE` | Export ended runs’ model steps to [local JSONL](../schools/necromancy/dataset.md) |
| `elegy` | `record` | Read one summon's complete record |
| `ledger` | `logs` | Read one summon's events |
| `epitaph prove RUN` | | Generate a Merkle inclusion proof for `RUN` |
| `epitaph verify FILE` | | Verify a saved Merkle inclusion proof `FILE` |
| `witness compare [PEERS...] [--live]` | | Compare epitaph chain views across peer witnesses (stored witnessings or `--live` endpoints) against split views |
| `key init-root FILE` | | Generate an offline Ed25519 root key at `FILE` |
| `demo` | | Show a real model responding to a prompt injection, a refused agent write, an exhausted request budget, and a held Git commit. Use `--model` to select the model. Type `y` to approve or use `--yes`. The demo removes its temporary workspace |
| `key sign-grant ROOT_KEY FAMILIAR PUBKEY` | | Sign an offline familiar grant for `FAMILIAR` and `PUBKEY` using `ROOT_KEY` |
| `familiar register-grant FILE` | | Register an offline-signed familiar grant `FILE` (verified against `config/root.pub`) |
| `assay` | `test` | Run an assay set; record a baseline or check drift |
| `assay compare A B` | | Compare two assay accounts `A` and `B` side by side |
| `attune PROVIDER/MODEL` | `probe PROVIDER/MODEL` | Probe live schema, seed, and output-cap behavior and record the report. [Provider attunement](../attune.md) |
| `satchel` | `tools` | List reagents and their tools |
| `petition` | `approval` | Review pending requests by ID. Permitting `authority.grant` gives the ritual standing permission. Permitting a held tool call authorizes that one call. `all` selects every pending request |
| `glean` | `sample` | Sample real runs as unlabeled assay cases |
| `drill R against FILE [given k=v ...]` | `cases R --against FILE [--arg k=v ...]` | Run a ritual against scripted model answers and expected outcomes; never contacts a model, never performs a write. Each repeatable input override applies to every case and takes precedence over the case’s input. A missing drill file is exit 3. Exit 14 if any case fails |
| `mcp` | | Serve rituals over MCP: `mcp` (stdio) or `mcp http ADDR:PORT` |
| `core` | | Run the core in the foreground; `core status` checks it; `core stop` ends it; `core restart` reloads it |
| `help` | | Show help |
| `version` | | Print the version |

`summonr` with no arguments opens the command workbench. `summonr scry` opens the dedicated observer.

## Clauses

| Keyword | Flag | Meaning |
| --- | --- | --- |
| `through M` | `--model M` | Model override for this run and its children |
| `at k=v ...` | `--set k=v ...` | Runtime settings |
| `given k=v ...` | `--arg k=v ...` | Ritual inputs |
| `reading k=PATH ...` | `--arg-file k=PATH ...` | Ritual inputs whose values are a regular file's UTF-8 text, read by the CLI (at most 1 MiB each), with one trailing newline dropped (as `$(cat FILE)` would), then converted like `given` values; an input may not come from both |
| `as NAME` | `--name NAME` | Assign a name (for example, when inscribing) |
| `attuning PROVIDER` | `--attune PROVIDER` | Grant or withdraw permission to probe a provider with `familiar allow` or `familiar withdraw` |
| `returning json` | `--json` | Answer as a JSON envelope |
| `then return [json]` | `--wait [--json]` | Wait for completion |
| `within 5m` | `--timeout 5m` | Bound the wait, not the work |
| `from R` | `--from R` | Open a reagent scope (grants) |
| `confirm` | `--confirm` | Review suspended grants from the owner's local socket. Include the reviewed hash to confirm |
| `hash H` | `--hash H` | Require the named ritual's current hash to match the reviewed hash when granting or confirming authority |
| `selecting a b` | `--select a,b` | Select tools in the open scope |
| `all` | `--all` | Select every tool in the open scope |
| `on k=v` | `--on k=v` | Resource scope of a permission |
| `on under=DIR` | `--under DIR` | A `file` or `sight` grant for any root at or beneath `DIR` ([roots chosen at run time](../concepts/authority.md#roots-chosen-at-run-time)) |
| `into k=v` | `--into k=v` | Destination scope of a permission |
| `version N` | `--version N` | Pin the preceding target or reagent |
| `replacement` | `--replace` | Explicitly replace the named target |
| `ritual NAME` | `--ritual NAME` | Export runs of this ritual |
| `since DATE` | `--since DATE` | Include runs ended on or after this UTC date in a dataset export |
| `until DATE` | `--until DATE` | Include runs ended on or before this UTC date in a dataset export |
| `outcome STATE` | `--outcome STATE` | Export runs with this outcome |
| `fingerprints-only` | `--fingerprints-only` | Replace recorded requests and responses with SHA-256 digests |
| `against SET` | `--against SET` | Assay set to run |
| `baseline` | `--baseline` | Record the account as the baseline |
| `tethered` | `--cancel-on-drop` | With `run --wait`: if this client goes away before the summon ends (killed, interrupted, or stopped by `--timeout`), the core cancels the summon instead of leaving it running, as `stop` would (see [Reliability](../concepts/reliability.md)) |
| `recording PATH` | `--record PATH` | `invoke` only: save every model call and every read or write tool call to a cassette (pure `data` operations are not recorded). Replaces an existing cassette; refuses (exit 2) a file that is not one |
| `replaying PATH` | `--replay PATH` | `invoke` only: answer model calls and reads from a cassette, fully offline; compute `data` operations; always simulate writes. A missing cassette is exit 3, an unparseable one exit 2 |
| `simulating` | `--simulate` | `invoke` only: authorize writes but do not perform them |

`recording`, `replaying` and `simulating` are each refused with `rehearse` or `--dry-run`, and `recording` together with `replaying` is refused; each is exit 2. `simulating` combines with `recording`; with `replaying` it is accepted but redundant, since a replay always simulates writes. The MCP server offers none of the three, nor `drill`, and the core refuses all three from an agent caller (exit 4). See [Safe building](../guides/safe-building.md).

While `--wait` (`then return`) waits and stderr is a terminal, one line on stderr is redrawn in place: items done, the child ritual at work (down to the deepest running descendant), how many child runs there are and how many failed, and the whole tree's requests, tokens and elapsed time:

```text
  ◑ △☉♂ s-36b7… labours · 3/25 · bughunt-test › bughunt-verdict · 26 children, 2 failed · 41 requests · 223,555 tokens · 12:03
```

Nothing is drawn when stderr is not a terminal, and stdout only ever carries the result, so `--json` output stays clean even in a terminal. The line is cleared before the result is printed.

Duplicate clauses are errors. `at` values are parsed as JSON when they can be (`at temperature=0.2` is a number) and kept as strings otherwise.

## Common invocations

```bash
# run and wait
summonr invoke inbox-triage given count=10 apply=true then return
summonr run inbox-triage --arg count=10 --arg apply=true --wait

# start and return immediately (prints the summon id)
summonr run inbox-triage --arg count=10

# preview
summonr rehearse inbox-triage given count=10

# pin a version and override settings
summonr run classify-message --version 1 --arg text="..." --set temperature=0 --wait

# grants
summonr grant inbox-triage from mail selecting search read on folder=Inbox
summonr allow inbox-triage --from mail --select search,read --on folder=Inbox
summonr revoke inbox-triage from mail selecting move

# petitions
summonr petition
summonr petition request inbox-triage
summonr petition permit p-bd5c4a92 p-0c1e7f22
summonr petition deny all

# manual summon sessions
summonr summon scratch through ollama/qwen3:8b given requests=10
summonr soul m-1234 to "Be concise."
summonr bind m-1234 as notes file ./notes.txt
summonr imbue m-1234 at temperature=0.2
summonr bid m-1234 to "Summarize the notes."
summonr lethe m-1234 1
summonr inscribe my-summary session m-1234

# assays & experiments
summonr assay classify-message against inbox-set.yaml baseline
summonr assay classify-message
summonr glean classify-message 10 against inbox-set.yaml
summonr sweep classify-message against ./sweep.yaml
summonr judge exp-1234
summonr weigh exp-1234

# safe building
summonr invoke route-form given form="..." recording cassettes/a.json then return
summonr invoke route-form given form="..." replaying cassettes/a.json then return
summonr invoke inbox-triage given apply=true simulating then return
summonr drill route-form against route-form.drill.yaml
summonr cases describe-image --against describe-image.drill.yaml --arg root=/home/me/images
```

## Choosing a home

`--home PATH` uses PATH as the Summonr home, exactly as `SUMMONR_HOME=PATH`
would, and wins over it. It may appear anywhere on the line
(`summonr --home ./lab run r`, `summonr mcp --home ./lab`), at most once. A
relative path is taken from the current directory. A core the command starts
inherits it, so an MCP host can point `summonr mcp --home LAB` at an isolated
lab without a shell wrapper.

`summonr core status --json` says what the core loaded:

```json
{"running": true, "pid": 4242, "home": "/abs/lab", "config_path": "/abs/lab/config/config.yaml",
 "config_loaded": true, "ollama_url": "http://127.0.0.1:11434", "socket": "/abs/lab/run/core.sock", ...}
```

`home` is `null` in the XDG layout. `config_loaded: false` means there is no
`config.yaml` and defaults apply. With no core running, `running` is `false`
and the other fields describe what a core started now would load.

## Help for one command

Every command and alias takes `--help` (or `-h`), anywhere after it:
`summonr run --help`, `summonr allow --help`, `summonr cases --help`. So does
`summonr help COMMAND`. It prints the usage, the flags with both spellings,
examples, and the exit codes that command can return. Nothing runs, and the
rest of the line is ignored, so `--help` can be added to any command an agent
is unsure of.

With `--json` it returns a descriptor:

```bash
summonr run --help --json
summonr help allow --json
```

```json
{"schema_version": 1, "ok": true, "error": null, "warnings": [], "data": {"command": {
  "command": "run", "aliases": ["invoke"], "summary": "...", "usage": "summonr run RITUAL|FILE ...",
  "flags": [{"flag": "--model M", "keyword": "through M", "meaning": "Model override"}, ...],
  "clauses": ["given k=v ...", "through M", ...],
  "examples": ["summonr run inbox-triage --arg count=10 --wait --json"],
  "exit_codes": {"0": "...", "7": "--timeout passed; the summon is still running", ...},
  "data_shape": {"id": "...", "outcome": "...", "result": "..."},
  "envelope": {"ok": "...", "outcome": "...", "data": "...", "error": "..."}}}}
```

`data_shape` lists the fields of `data` in that command's envelope; it is
`null` for commands whose reply is not described yet. An unknown command is
exit 3. `summonr help --json` (no command) still lists every command and
clause.

## JSON output

With `--json`, every command prints one envelope:

```json
{"schema_version": 1, "ok": true, "outcome": null, "data": { ... }, "error": null, "warnings": []}
```

`ok` and `outcome` answer different questions:

- **`ok`** is transport status: the request was understood and answered. On
  failure, `ok` is `false` and `error` carries a stable code and message.
  CLI syntax errors can also carry the zero-based `error.arg_index`.
  [Error codes](outcomes.md#structured-contract-errors)
- **`outcome`** is the run's verdict. A run that ran and failed is
  `"ok": true, "outcome": "failed"` (exit 11), so check `outcome`, not `ok`,
  to know whether a run succeeded.

| Command | Top-level `outcome` |
| --- | --- |
| `run --wait`, `wait`, `record` | the same as `data.outcome`: `returned`, `abstained`, `exhausted`, `cancelled`, `invalid`, `failed`, `unverified`, `interrupted`, or `drifted` (exit 12, from `replay --strict` with unused recorded entries) |
| `run` without `--wait`, `record` of a running summon | `null` |
| `cases` (drill) | `passed` if every case passed, else `failed` |
| every other command, and every `ok: false` envelope | `null` |

`outcome` was added within `schema_version` 1: every earlier field is
unchanged, and `data.outcome` is still there. The process
[exit code](outcomes.md) tells you the class of failure without parsing.

## Offline compiler

`validate FILE --json` and `compile FILE --json` are equivalent. They read the file and saved child definitions, return the canonical compiled contract and diagnostics, and make no backend calls or state changes. Unlike rehearsal, compilation does not inspect a live backend fingerprint.

Invocation idempotency keys, expected contract hashes and caller limit overrides are currently exposed through MCP and the local RPC `invoke` method. They do not yet have CLI clause spellings.
