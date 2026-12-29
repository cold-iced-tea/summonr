# Summonr Walkthroughs and Worked Examples

This guide collects the hands-on walkthroughs, worked production example, benchmark summary, and MCP agent setup linked from [`README.md`](../README.md).

All CLI transcripts below were executed on Linux against a clean build of `master` (`0.6.0-dev`, commit `2cd5bd6`, [`Cargo.toml`](../Cargo.toml)); differences from the published **`v0.5.0`** release are noted inline (see [`CHANGELOG.md`](../CHANGELOG.md)).

## 1. Run `summonr demo` (offline or with a local model)

With no model server running, `summonr demo` replays a recorded 5-question financial arithmetic cassette ([`examples/tatqa/sample-5.json`](../examples/tatqa/sample-5.json) and [`examples/tatqa/gemma-4-26b-sample.cassette.json`](../examples/tatqa/gemma-4-26b-sample.cassette.json)), verifies the receipt chain with zero live model calls, and removes its temporary `SUMMONR_HOME`:

```console
$ summonr demo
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

With a real model available—for example local Ollama with `qwen3:4b` ([model setup](../book/src/start/install.md#connect-a-model))—`summonr demo --model ollama/qwen3:4b` inspects recent Git commits (or creates a temporary Git playground when run outside a repository), counts commits in deterministic `data` steps, asks one model step to draft release notes, holds `RELEASE-NOTES.draft.md` for interactive approval (**Enter** declines; `--yes` approves), verifies the signed receipt, and cleans up its temporary `SUMMONR_HOME`:

```console
$ summonr demo --model ollama/qwen3:4b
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

Save `tidy-note.yaml` to read one note from `/tmp/notes`, have `ollama/qwen3:4b` fix typos into a schema-checked JSON field, and hold the write to `/tmp/tidy` for human approval (`file` roots must be real absolute paths and do not expand `~`):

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
  - {reagent: file, action: read_text, on: {root: /tmp/notes}}
  - {reagent: file, action: write_text, on: {root: /tmp/tidy}}
mana: {requests: 1, tokens: 8000, time: 2m}
steps:
  - id: note
    operation: file.read_text
    arguments: {root: /tmp/notes, path: "${inputs.name}"}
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
    arguments: {root: /tmp/tidy, path: "${inputs.name}", text: "${steps.tidy.output.corrected_text}"}
    hold: true
return:
  saved: "${inputs.name}"
```

Save the ritual to an isolated `SUMMONR_HOME` and try running it **before** granting any permission:

```console
$ summonr inscribe tidy-note.yaml
Inscribed tidy-note as version 1.
  hash       28b97c2426563c27873a5be7f8690d18243d68773b538b060b2f1ad69dc4b683
  note                                   read              file.read_text · deterministic over live state
  tidy                                   read              ollama/qwen3:4b · probabilistic
                                         ↳ output is a model's claim; its structure is checked
  save                                   idempotent write  file.write_text · deterministic
                                         ↳ not observed afterward; the tool's own report is the only evidence
                                         ↳ held as a petition until approved
$ summonr run tidy-note --arg name=monday.md --wait
summonr: ritual `tidy-note` requires authority it has not been granted:
  file.read_text on root=/tmp/notes
  file.write_text on root=/tmp/tidy
  to grant it:
    summonr allow tidy-note --from file --select read_text --on root=/tmp/notes
    summonr allow tidy-note --from file --select write_text --on root=/tmp/tidy
```

That ungranted invocation exits `4` (`not_authorized`, [`book/src/language/outcomes.md`](../book/src/language/outcomes.md)) before reading files or calling the model.

Now create `/tmp/notes/monday.md` and `/tmp/tidy`, grant both scopes, run again, inspect and permit the held **petition**, and verify the receipt chain:

```console
$ mkdir -p /tmp/notes /tmp/tidy
$ printf 'hte server crashed at 2am after the deploy. rolback needed.\n' > /tmp/notes/monday.md
$ summonr allow tidy-note --from file --select read_text --on root=/tmp/notes
Granted tidy-note file.read_text on root=/tmp/notes
$ summonr allow tidy-note --from file --select write_text --on root=/tmp/tidy
Granted tidy-note file.write_text on root=/tmp/tidy hold=always
  lower with: summonr allow tidy-note … --hold never (needs presence)
$ summonr run tidy-note --arg name=monday.md --wait
{
  "saved": "monday.md"
}
* ELEGY AWAITING LEAVE (held) · 00:01 · 1 request · 77 tokens
  release    ollama/qwen3:4b: unload requested
$ summonr petition
* 1 PETITIONS AWAIT
  p-5eac078dfee0e8c9acbbfdeaceb6cac1  ·  0s ago
    One held action by "tidy-note" in run "s-b9519ab4d1aef83d0176e1c282e28fc4": file.write_text
    Arguments: /tmp/tidy/monday.md (60 bytes): The server crashed at 2am after the deploy. Rollback needed.
    Permitting authorizes this request only. The core checks the recorded and current grants before acting.
             bound to new file (target does not exist yet)
             held by: the owner's floor, step hold
             tidy: {"corrected_text":"The server crashed at 2am after the deploy. Rollback needed."}

  permit: summonr petition permit ID...   or   summonr petition permit all through p-5eac078dfee0e8c9acbbfdeaceb6cac1
  deny:   summonr petition deny ID...     or   summonr petition deny all
  emend:  summonr petition emend ID... FIELD=VALUE...   (deny, and record the right answer)
$ summonr petition permit p-5eac078dfee0e8c9acbbfdeaceb6cac1
  ✓ p-5eac078dfee0e8c9acbbfdeaceb6cac1 applied file.write_text {"path":"monday.md","root":"/tmp/tidy","text":"The server crashed at 2am after the deploy. Rollback needed."} reported by the tool
$ cat /tmp/tidy/monday.md
The server crashed at 2am after the deploy. Rollback needed.
$ summonr verify
✓ Verified 2 epitaphs.
```

*(Note on versions: on unreleased `master`, a root run ending with a pending held write exits `6` with outcome `held`, [`crates/summonr-proto/src/outcome.rs`](../crates/summonr-proto/src/outcome.rs). In published `v0.5.0`, it exited `0` with outcome `returned` while holding the petition.)*

Grants bind to both the ritual's name and its prepared content hash: editing a ritual and running `summonr inscribe tidy-note.yaml --replace` suspends existing grants until you review the structural diff and confirm with `summonr allow tidy-note --confirm`.

## 3. Connect an MCP coding agent as a `familiar`

A named **familiar** gives an MCP client its own Ed25519 key and a closed list of rituals it is allowed to invoke:

> **Same-user shell boundary:** `core.sock` authenticates local callers by OS user credentials. If an agent with shell access (such as Claude Code, Codex, or Gemini CLI) runs as your Linux user, it can open `core.sock` directly and act as you—including approving its own held writes. Familiar bounds are OS-enforced when the client speaks **MCP only (no shell)**, or runs as a **separate Linux user** connecting through `agent.sock` (`summonr mcp --socket /run/summonr-agents/agent.sock`). See **[Isolating your agent](../book/src/start/agent-isolation.md)**.

```console
$ export SUMMONR_HOME=/tmp/summonr-home
$ summonr inscribe tests/fixtures/rituals/total-receipt.yaml
Inscribed total-receipt as version 1.
  hash       800bae56f3c25e7ec7398004f80b5a598d503059f94f15b3bf1bbf1ab9c78866
  receipt                                pure              data.parse_json · deterministic
  total                                  pure              data.sum_integers · deterministic
$ summonr familiar new claude
* FAMILIAR · claude
  key        ed25519:rrFizGG7hqf0UFT6ZSCV9_z2n-qO98U6TnFwahEuwpk
  fingerprint d391 523e 1d9b 9b0b 670b 5771 3540 652d e112 db41 6871 8b23 e0d4 0a84 407a 66a0
              ##. ..# .#.
              #.. ... .#.
              ### #.# ..#
  key file   /tmp/summonr-home/config/familiars/claude.key
It may call nothing yet: summonr familiar allow NAME RITUAL...
$ summonr familiar allow claude total-receipt
claude may call: ["total-receipt"]
```

Point your MCP client at `summonr mcp --name claude` over stdio. Over MCP, a familiar can invoke only rituals allowed to it and submit draft definitions via `propose_ritual`; it cannot issue grants, accept proposals, or approve held petitions. Accepted proposals start with zero grants ([Tutorial Chapter 3](../book/src/tutorial/03-your-agent-writes-one.md), [MCP reference](../book/src/cli-mcp/mcp.md)).

## 4. Worked example: an on-call responder (`examples/on-call/`)

Instead of giving a language model `podman` or `kubectl` in a shell, [`examples/on-call/config.yaml`](../examples/on-call/config.yaml) allowlists five non-shell commands (`svc-status`, `svc-digest`, `svc-logs`, `svc-restart`, `svc-rollback`) with closed `enum` parameters, and [`examples/on-call/on-call.yaml`](../examples/on-call/on-call.yaml) caps the run to `1` model request, `4000` tokens, `12` tool calls, and `2m`.

`summonr rehearse` inspects the static effect plan and deterministic/probabilistic boundary before any command or model runs:

```console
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
```

Every write step carries `hold: true` and `digest_command: svc-digest`. If another operator deploys or rolls back while the petition waits, `summonr petition permit` fails with exit `5` (`stale`). Full container setup, prompt-injection log test, and Kubernetes equivalent: **[An AI on-call engineer](../book/src/examples/on-call.md)**.

## 5. Benchmark: letting code do the arithmetic (TAT-QA)

From **[TAT-QA: let code do the arithmetic](../book/src/examples/tatqa.md)** ([`examples/tatqa/`](../examples/tatqa/README.md))—300 pre-registered arithmetic questions from [TAT-QA](https://github.com/NExTplusplus/TAT-QA) (Zhu et al., ACL 2021, official exact-match metric requiring both number and scale to match), evaluated once on a local Gemma 4 26B server at temperature `0`:

| Method | Test 300 EM (95% CI) | Tokens / question | Time / question |
| --- | --- | --- | --- |
| Direct answer | 53.0% (47.7–58.7) | 657 | 0.5 s |
| Chain of thought | 57.3% (52.0–63.0) | 2,912 | 16.3 s |
| **Summonr** (model picks cells & expression; code checks grounding & computes) | **78.0% (73.0–82.3)** | **874** | **0.7 s** |

**Caveats** ([`book/src/examples/tatqa.md`](../book/src/examples/tatqa.md)):
- Tested on one local model (Gemma 4 26B) on TAT-QA's arithmetic subset only; other models and non-arithmetic tasks will differ.
- Summonr's ritual was tuned once on a separate 150-question dev sample before freezing for test 300, whereas direct and chain-of-thought prompts were not tuned on dev.
