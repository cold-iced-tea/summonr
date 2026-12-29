# Summonr Walkthroughs and Worked Examples

This guide collects the hands-on walkthroughs, worked production example, benchmark summary, and MCP agent setup linked from [`README.md`](../README.md).

All CLI transcripts below were executed on Linux against a clean build of `master` (`0.6.0-dev`, [`Cargo.toml`](../Cargo.toml)) with `summonr` on `PATH`; differences from the published **`v0.5.0`** release are noted inline (see [`CHANGELOG.md`](../CHANGELOG.md)). Every walkthrough uses `mktemp -d` so repeated runs never collide or touch personal state.

## 1. Run `summonr demo` (offline replay or live local model)

When `summonr demo` is called without `--model`, `--repo`, or `--since` and model discovery finds neither a reachable `default_model` in `config.yaml` nor a reachable Ollama model (`src/cli/release_demo.rs`, `src/cli/work.rs`), it replays a bundled 5-question financial arithmetic cassette ([`examples/tatqa/sample-5.json`](../examples/tatqa/sample-5.json), [`examples/tatqa/gemma-4-26b-sample.cassette.json`](../examples/tatqa/gemma-4-26b-sample.cassette.json)). Setting a fresh `SUMMONR_HOME` and an unreachable `SUMMONR_OLLAMA_URL` forces this offline replay even if Ollama is running locally:

```console
$ export SUMMONR_HOME="$(mktemp -d)"
$ SUMMONR_OLLAMA_URL=http://127.0.0.1:1 summonr demo
No model found: replaying a real recorded run (Gemma 4 26B, 2026-12-05). Get a model to run it live: https://github.com/cold-iced-tea/summonr/blob/master/book/src/start/install.md#connect-a-model

[1/5] What is the change in balance between 2017 and 2018 at January 1?
  Table (excerpt):
    |  | Year Ended December 31, |
    | 2019 | 2018 | 2017
    Balance at January 1 | $1,402 | $1,271 | $276
    Increases for tax positions related to the current year | — | 131 | 995
  Model picked: [1271, 276] -> expression: 1271 - 276
  Code computed: 995 thousand  |  Gold: 995 thousand  [MATCH]

[2/5] What is the revenue from Canada in 2019 as a percentage of the total revenue in 2019?
  Table (excerpt):
    |  | Year Ended February 28, |
    | 2019 | 2018 | 2017
    United States | 268,453 | 265,613 | 259,974
    Europe, Middle East and Africa | 49,496 | 45,830 | 49,918
  Model picked: [9815, 363800, 100] -> expression: 9815 / 363800 * 100
  Code computed: 2.70 percent  |  Gold: 2.70 percent  [MATCH]

[3/5] What is the percentage change in total segment net revenues between 2018 and 2019?
  Table (excerpt):
    |  | Year Ended December 31, 2019 |  |
    | Activision | Blizzard | King | Total
    Segment Revenues |  |  |  |
    Net revenues from external customers | $2,219 | $1,676 | $2,031 | $5,926
  Model picked: [5969, 6835, 6835, 100] -> expression: (5969 - 6835) / 6835 * 100
  Code computed: -12.67 percent  |  Gold: -12.67 percent  [MATCH]

[4/5] What is the average FY19 individual payout amount?
  Table (excerpt):
    | FY19 EAIP NEO Payout Amounts |  |  |  |
    NEO | Base Salary | Annual Incentive Target (%) | Company Performance Funding (%) | Individual Performance Factor (%) | Individual Payout Amount ($)(4)
    Gregory S. Clark(1) | 1,000,000 | 150 | n/a | n/a | 0
    Nicholas R. Noviello(2) | 650,000 | 100 | n/a | n/a | 487,500
  Model picked: [0, 487500, 109648, 152172, 213600, 5] -> expression: (0 + 487500 + 109648 + 152172 + 213600) / 5
  Code refused:  invalid output: step refuse: the expression uses a number that is not in the report  |  Gold: 192584 (none)  [REFUSED]

[5/5] How much did the level 1 FVOCI change by from 2018 year end to 2019 year end?
  Table (excerpt):
    | Level 1 | Level 2 | Level 3 | Total
    | RMB’Million | RMB’Million | RMB’Million | RMB’Million
    As at 31 December 2019 |  |  |  |
    FVPL | 14,766 | 5,091 | 116,079 | 135,936
  Model picked: [74707, 41578] -> expression: 74707 - 41578
  Code computed: 33129 million  |  Gold: 33129 million  [MATCH]

Sample score (first 5 of pre-registered TAT-QA test 300): 4/5 exact match (1 grounded-check refusal).

Full 300-question TAT-QA arithmetic benchmark (local Gemma 4 26B, temperature 0):
  Method              Test 300 EM   Tokens/q   Time/q
  direct              53.0%         657        0.5 s
  chain of thought    57.3%         2,912      16.3 s
  Summonr             78.0%         874        0.7 s
Method & caveats: https://github.com/cold-iced-tea/summonr/blob/master/book/src/examples/tatqa.md
Receipt: verified (1 epitaphs). Cassette: verified (0 live model calls).
```

With a real model available—for example local Ollama serving `qwen3:4b` ([model setup](../book/src/start/install.md#connect-a-model))—`summonr demo --model ollama/qwen3:4b` inspects recent Git commits (or seeds a disposable Git playground when run outside a repository), counts commits in deterministic `data` steps, asks one model step to draft release notes, holds `RELEASE-NOTES.draft.md` for interactive approval (**Enter** declines; `--yes` approves), verifies the signed receipt, and deletes its ephemeral workspace:

```console
$ PLAY="$(mktemp -d)"
$ (cd "$PLAY" && summonr demo --model ollama/qwen3:4b)
SUMMONR DEMO · temporary Git playground
Run this inside one of your own repos to get real notes.
3 commits, 1 author, 2 files (counted in code)
Commit types: 1 fix, 2 feat

Model (ollama/qwen3:4b) drafted a held write to RELEASE-NOTES.draft.md:

# Journal improvements

## Highlights

- Find entries by title or tag
- Create local journal
- Preserve blank entries on save

## Fixes

- preserve blank journal entries when saving

Journal now supports local storage and better search.

Write this draft? [y/N]
Draft declined. No file written.
Allowed: read the git log of this repo; write one file (held). Nothing else.
Spent: 1 of 1 model request, 251 tokens.
Receipt: verified.
Next: have your agent write a ritual for you → https://github.com/cold-iced-tea/summonr/blob/master/book/src/tutorial/03-your-agent-writes-one.md
```

## 2. Write a ritual: refusal, grant, held write, and receipt

Save `tidy-note.yaml` in a scratch folder. `file` roots must be real absolute paths (`~` is not expanded), so the snippet below uses `/path/to/notes` and `/path/to/tidy` placeholders that we substitute with a unique `mktemp -d` directory before inscribing:

```yaml
language_version: 1
ritual: tidy-note
description: Read one note, have a model tidy it, and hold the write for your approval.
inputs:
  name: {type: string}
model: ollama/qwen3:4b
reagents:
  file: {select: [read_text, write_text]}
requires:
  - {reagent: file, action: read_text, on: {root: /path/to/notes}}
  - {reagent: file, action: write_text, on: {root: /path/to/tidy}}
mana: {requests: 1, tokens: 8000, time: 2m}
steps:
  - id: note
    operation: file.read_text
    arguments: {root: /path/to/notes, path: "${inputs.name}"}
  - id: tidy
    model:
      instructions: Proofread the text. Fix every typo, capitalize the start of each sentence, and change no facts.
      prompt: "${steps.note.output.text}"
      schema:
        type: object
        additionalProperties: false
        required: [corrected_text]
        properties: {corrected_text: {type: string}}
  - id: save
    operation: file.write_text
    arguments: {root: /path/to/tidy, path: "${inputs.name}", text: "${steps.tidy.output.corrected_text}"}
    hold: true
return:
  saved: "${inputs.name}"
```

Create a fresh workspace with `mktemp -d`, substitute its paths into `tidy-note.yaml`, inscribe it, and try running it **before** granting any permission:

```console
$ WORKDIR="$(mktemp -d)"
$ export SUMMONR_HOME="$WORKDIR/home"
$ mkdir -p "$WORKDIR/notes" "$WORKDIR/tidy"
$ sed -e "s|/path/to/notes|$WORKDIR/notes|g" -e "s|/path/to/tidy|$WORKDIR/tidy|g" \
    tidy-note.yaml > "$WORKDIR/tidy-note.yaml"
$ summonr inscribe "$WORKDIR/tidy-note.yaml"
Inscribed tidy-note as version 1.
  hash       e3a11e86193515a9673c7bb7f033c5a744f29e5795c4b1ad1c329eef2b3cd60d
  note                                   read              file.read_text · deterministic over live state
  tidy                                   read              ollama/qwen3:4b · probabilistic
                                         ↳ output is a model's claim; its structure is checked
  save                                   idempotent write  file.write_text · deterministic
                                         ↳ not observed afterward; the tool's own report is the only evidence
                                         ↳ held as a petition until approved
$ summonr run tidy-note --arg name=monday.md --wait
summonr: ritual `tidy-note` requires authority it has not been granted:
  file.read_text on root=/tmp/tmp.P0zZSk6gqF/notes
  file.write_text on root=/tmp/tmp.P0zZSk6gqF/tidy
  to grant it:
    summonr allow tidy-note --from file --select read_text --on root=/tmp/tmp.P0zZSk6gqF/notes
    summonr allow tidy-note --from file --select write_text --on root=/tmp/tmp.P0zZSk6gqF/tidy
```

That ungranted invocation exits `4` (`not_authorized`, [`book/src/language/outcomes.md`](../book/src/language/outcomes.md)) before reading files or calling the model.

Now write a sample note into `"$WORKDIR/notes/monday.md"`, issue both grants, run again (with Ollama serving `qwen3:4b`), inspect and permit the held **petition**, and verify the receipt chain:

```console
$ printf 'hte server crashed at 2am after the deploy. rolback needed.\n' > "$WORKDIR/notes/monday.md"
$ summonr allow tidy-note --from file --select read_text --on "root=$WORKDIR/notes"
Granted tidy-note file.read_text on root=/tmp/tmp.P0zZSk6gqF/notes
$ summonr allow tidy-note --from file --select write_text --on "root=$WORKDIR/tidy"
Granted tidy-note file.write_text on root=/tmp/tmp.P0zZSk6gqF/tidy hold=always
  lower with: summonr allow tidy-note … --hold never (needs presence)
$ summonr run tidy-note --arg name=monday.md --wait
{
  "saved": "monday.md"
}
* ELEGY AWAITING LEAVE (held) · 00:01 · 1 request · 77 tokens
  release    ollama/qwen3:4b: unload requested
$ summonr petition
* 1 PETITIONS AWAIT
  p-823beba67eaefd743cb09991ac3903ef  ·  0s ago
    One held action by "tidy-note" in run "s-1c096ea75dc60d482b49c2e15fea2ab5": file.write_text
    Arguments: /tmp/tmp.P0zZSk6gqF/tidy/monday.md (60 bytes): The server crashed at 2am after the deploy. Rollback needed.
    Permitting authorizes this request only. The core checks the recorded and current grants before acting.
             bound to new file (target does not exist yet)
             held by: the owner's floor, step hold
             tidy: {"corrected_text":"The server crashed at 2am after the deploy. Rollback needed."}

  permit: summonr petition permit ID...   or   summonr petition permit all through p-823beba67eaefd743cb09991ac3903ef
  deny:   summonr petition deny ID...     or   summonr petition deny all
  emend:  summonr petition emend ID... FIELD=VALUE...   (deny, and record the right answer)
$ summonr petition permit p-823beba67eaefd743cb09991ac3903ef
  ✓ p-823beba67eaefd743cb09991ac3903ef applied file.write_text {"path":"monday.md","root":"/tmp/tmp.P0zZSk6gqF/tidy","text":"The server crashed at 2am after the deploy. Rollback needed."} reported by the tool
$ cat "$WORKDIR/tidy/monday.md"
The server crashed at 2am after the deploy. Rollback needed.
$ summonr verify
✓ Verified 2 epitaphs.
$ summonr core stop
The core is stopping.
```

*(Note on versions: on unreleased `master`, a root run ending with a pending held write exits `6` with outcome `held`, [`crates/summonr-proto/src/outcome.rs`](../crates/summonr-proto/src/outcome.rs). In published `v0.5.0`, it exited `0` with outcome `returned` while holding the petition.)*

Grants bind to both the ritual's name and its prepared content hash: editing a ritual and running `summonr inscribe "$WORKDIR/tidy-note.yaml" --replace` suspends existing grants until you inspect the diff with `summonr allow tidy-note --confirm` (review-only) and approve the printed hash with `summonr allow tidy-note --confirm --hash HASH` ([`crates/summonr-core/src/core/grants.rs`](../crates/summonr-core/src/core/grants.rs)). If `--replace` restores an earlier version's exact content hash, grants previously bound to that hash reactivate immediately with a warning.

## 3. Connect an MCP coding agent as a `familiar`

A named **familiar** gives an MCP client its own Ed25519 key and a closed list of rituals it is allowed to invoke:

> **Same-user shell boundary:** `core.sock` authenticates local callers by OS user credentials. If an agent with shell access (such as Claude Code, Codex, or Gemini CLI) runs as your Linux user, it can open `core.sock` directly and act as you—including approving its own held writes. In an **MCP-only setup** (no shell or host-file tools enabled), the MCP client host confines the model to the `summonr mcp` bridge. For **OS-kernel enforcement** against a shell-capable agent on Linux, run the agent as a **separate Linux user** connecting through `agent.sock` (`summonr mcp --socket /run/summonr-agents/agent.sock`), where `SO_PEERCRED` maps its UID to the familiar. See **[Isolating your agent](../book/src/start/agent-isolation.md)**.

From the `summonr` repository root, test creating a familiar in a fresh `mktemp -d` home:

```console
$ export SUMMONR_HOME="$(mktemp -d)"
$ summonr inscribe tests/fixtures/rituals/total-receipt.yaml
Inscribed total-receipt as version 1.
  hash       800bae56f3c25e7ec7398004f80b5a598d503059f94f15b3bf1bbf1ab9c78866
  receipt                                pure              data.parse_json · deterministic
  total                                  pure              data.sum_integers · deterministic
$ summonr familiar new claude
* FAMILIAR · claude
  key        ed25519:JnAAIO7tur_WCE95MQtlyvxDnwOHf3utVbJ7d82GyyY
  fingerprint 3f99 95e6 03be 9fa8 1fa5 58e5 cd86 9518 5016 6697 22b5 775e 0067 06b4 8b39 b728
              ..# ..# .#.
              ### #.. #.#
              ### ##. ###
  key file   /tmp/tmp.1299DJM5bs/config/familiars/claude.key
It may call nothing yet: summonr familiar allow NAME RITUAL...
$ summonr familiar allow claude total-receipt
claude may call: ["total-receipt"]
```

Point your MCP client at `summonr --home "$SUMMONR_HOME" mcp --name claude` over stdio (passing `--home` explicitly ensures a client launched outside this shell reaches the same temporary home; omit `--home` when using your default user home). Over MCP, a familiar can invoke only rituals allowed to it and submit draft definitions via `propose_ritual`; it cannot issue grants, accept proposals, or approve held petitions. Accepted proposals for **new rituals** start with zero grants; accepted **revision proposals** (on unreleased `master`, [`crates/summonr-core/src/core/proposals.rs`](../crates/summonr-core/src/core/proposals.rs)) keep active grants only if the prepared content hash is unchanged, or reactivate grants bound to a matching older hash when accepted with `--confirm` ([Tutorial Chapter 3](../book/src/tutorial/03-your-agent-writes-one.md), [MCP reference](../book/src/cli-mcp/mcp.md)).

When finished with the MCP session, stop the temporary core:

```console
$ summonr core stop
The core is stopping.
```

## 4. Worked example: an on-call responder (`examples/on-call/`)

Instead of giving a language model `podman` or `kubectl` in a shell, [`examples/on-call/config.yaml`](../examples/on-call/config.yaml) allowlists five non-shell commands (`svc-status`, `svc-digest`, `svc-logs`, `svc-restart`, `svc-rollback`) with closed `enum` parameters, and [`examples/on-call/on-call.yaml`](../examples/on-call/on-call.yaml) sets `mana: {requests: 1, tokens: 4000, tool_calls: 12, time: 2m}` (generation is capped and overruns stop dependent steps, though a single request's prompt tokens are reported after inference).

Because `on-call.yaml` holds `cmd.write` steps bound via `digest_command: svc-digest`, `$SUMMONR_HOME/config/config.yaml` must declare those commands before `summonr inscribe` validates target bindings—and on `master`, a `cmd.write` command's `cwd` may not enclose `$SUMMONR_HOME`. From the repository root, stage `SUMMONR_HOME` and a sibling `run` working directory inside `mktemp -d`, then rehearse the static effect plan:

```console
$ WORKDIR="$(mktemp -d)"
$ export SUMMONR_HOME="$WORKDIR/home"
$ mkdir -p "$SUMMONR_HOME/config" "$WORKDIR/run"
$ sed "s|cwd: /tmp|cwd: $WORKDIR/run|" examples/on-call/config.yaml > "$SUMMONR_HOME/config/config.yaml"
$ summonr inscribe examples/on-call/on-call.yaml
Inscribed on-call as version 1.
  hash       69c0522775dca6aae3c41a536cb7bc754f5c682df811b5037edb41acfbea24cc
  raw_status                             read              cmd.read · deterministic over live state
  status                                 pure              data.parse_json · deterministic
  raw_logs                               read              cmd.read · deterministic over live state
  log_lines                              pure              data.lines · deterministic
  error_lines                            pure              data.filter · deterministic
  error_count                            pure              data.count · deterministic
  decide                                 read              ollama/qwen3:4b · probabilistic
                                         ↳ output is a model's claim; its structure is checked
  maybe_rollback/rollback                write             cmd.write · deterministic over live state
                                         ↳ not observed afterward; the tool's own report is the only evidence
                                         ↳ held as a petition until approved
  maybe_restart/restart                  write             cmd.write · deterministic over live state
                                         ↳ not observed afterward; the tool's own report is the only evidence
                                         ↳ held as a petition until approved
$ summonr allow on-call --from cmd --select read --on command=svc-status
Granted on-call cmd.read on command=svc-status
$ summonr allow on-call --from cmd --select read --on command=svc-logs
Granted on-call cmd.read on command=svc-logs
$ summonr allow on-call --from cmd --select write --on command=svc-restart
Granted on-call cmd.write on command=svc-restart hold=always
  lower with: summonr allow on-call … --hold never (needs presence)
$ summonr allow on-call --from cmd --select write --on command=svc-rollback
Granted on-call cmd.write on command=svc-rollback hold=always
  lower with: summonr allow on-call … --hold never (needs presence)
$ summonr rehearse on-call
* REHEARSAL · on-call version 1
  hash       69c0522775dca6aae3c41a536cb7bc754f5c682df811b5037edb41acfbea24cc
  inputs     {"log_lines":"20","previous_tag":"v1","service":"payments-api"}
  model      ollama/qwen3:4b
  mana       {"requests":1,"time":"2m","tokens":4000,"tool_calls":12}
  generation cap decide through ollama/qwen3:4b · 4,000 tokens (mana)
  context window decide through ollama/qwen3:4b · 262,144 tokens (ollama_show)
  attunement decide through ollama/qwen3:4b · undeclared
* EFFECTS
  raw_status                             read              cmd.read · deterministic over live state
  status                                 pure              data.parse_json · deterministic
  raw_logs                               read              cmd.read · deterministic over live state
  log_lines                              pure              data.lines · deterministic
  error_lines                            pure              data.filter · deterministic
  error_count                            pure              data.count · deterministic
  decide                                 read              ollama/qwen3:4b · probabilistic
                                         ↳ output is a model's claim; its structure is checked
  maybe_rollback/rollback                write             cmd.write · deterministic over live state
                                         ↳ not observed afterward; the tool's own report is the only evidence
                                         ↳ held as a petition until approved
  maybe_restart/restart                  write             cmd.write · deterministic over live state
                                         ↳ not observed afterward; the tool's own report is the only evidence
                                         ↳ held as a petition until approved
* AUTHORITY
  every required permission is granted
  No inference, tool call, or external action was performed. Model decisions and live tool results stay unresolved.
$ summonr core stop
The core is stopping.
```

Each write step sets `hold: true` in `on-call.yaml`, while its command definition in `config.yaml` sets `digest_command: svc-digest` (which reads `{{.Image}}`, the container's image ID). Before running a permitted write, `summonr petition permit` re-runs `svc-digest` and refuses with exit `5` (`stale`) if that image ID changed—though redeploying the identical image ID, or a change in the narrow window between the digest command and the write command, is not detected ([`crates/summonr-reagents/src/reagents/cmd_reagent.rs`](../crates/summonr-reagents/src/reagents/cmd_reagent.rs)). Full container setup, prompt-injection log test, and Kubernetes equivalent: **[An AI on-call engineer](../book/src/examples/on-call.md)**.

## 5. Benchmark: letting code do the arithmetic (TAT-QA)

From **[TAT-QA: let code do the arithmetic](../book/src/examples/tatqa.md)** ([`examples/tatqa/`](../examples/tatqa/README.md))—300 pre-registered arithmetic questions from [TAT-QA](https://github.com/NExTplusplus/TAT-QA) (Zhu et al., ACL 2021, official exact-match metric requiring both number and scale to match), evaluated once on a local Gemma 4 26B server at temperature `0`:

| Method | Test 300 EM (95% CI) | Tokens / question | Time / question |
| --- | --- | --- | --- |
| Direct answer | 53.0% (47.7–58.7) | 657 | 0.5 s |
| Chain of thought | 57.3% (52.0–63.0) | 2,912 | 16.3 s |
| **Summonr** (model writes expression & scale; code checks literals & computes) | **78.0% (73.0–82.3)** | **874** | **0.7 s** |

**Caveats** ([`book/src/examples/tatqa.md`](../book/src/examples/tatqa.md), [`examples/tatqa/tatqa-calc.py`](../examples/tatqa/tatqa-calc.py)):
- Tested on one local model (Gemma 4 26B) on TAT-QA's arithmetic subset only; other models and non-arithmetic tasks will differ.
- Summonr's ritual was tuned once on a separate 150-question dev sample before freezing for test 300, whereas direct and chain-of-thought prompts were not tuned on dev.
- [`examples/tatqa/tatqa-calc.py`](../examples/tatqa/tatqa-calc.py) checks only that each number in the expression appears somewhere in the report text or is one of seven auxiliary constants (`1, 2, 3, 4, 12, 100, 1000`); it does not verify that the model picked the right cell, row, or period.
