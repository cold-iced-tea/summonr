# Summonr

**Write exactly what your AI processes do. Summonr makes sure that's all they do.**

That holds for the processes you run through Summonr. If your agent shares your OS user and shell, the wards bind the rituals it runs, not the agent itself ([isolate your agent](book/src/start/agent-isolation.md)).

Summonr is a language and local daemon for processes that use LLMs. It is **not a library** you import: it runs as a separate background service (the **core**, listening on Unix socket `core.sock`, mode `0600`), and your CLI, scripts, or AI agents talk to it over the command line or MCP (Model Context Protocol). Keeping permission checks, budgets, and approvals outside the program being checked is the point.

You write a task once as a **ritual** (a versioned YAML or JSON procedure): typed inputs, deterministic built-in steps, bounded model steps, allowed tool scopes, and per-run **mana** (the most a run may spend). Summonr enforces those boundaries in code—never in a prompt—and writes a hash-chained record signed with this core's local Ed25519 key (generated on first start). **Every run is data you keep:** inputs, exact model payloads, replies, and your approval decisions stay in your local SQLite store ready to inspect, replay offline, or sample into test sets.

## Quick start

Requires **Rust 1.88+**, a **C compiler and linker** (for bundled SQLite), and **Git** on Linux/Unix (a cold build fetches dependencies), plus a real model backend: local Ollama (`ollama serve` if not running, then `ollama pull qwen3:4b`), any OpenAI-compatible server, or Anthropic ([model setup & `config.yaml`](book/src/start/install.md#connect-a-model)).

```bash
git clone https://github.com/cold-iced-tea/summonr && cd summonr
cargo build
cargo install --locked --path .
```

### 1. Run the demo in your repo

Run `summonr demo` inside any Git repository (outside a repo, it runs against a small disposable playground):

```bash
summonr demo --model ollama/qwen3:4b
```

It reads recent Git history (`git.log`, read-only on this repo), counts and groups commits in deterministic `data` code, asks one bounded model step to draft release notes, holds writing `RELEASE-NOTES.draft.md` as a **petition** (approval request—pressing **Enter** at `[y/N]` declines and writes nothing; `--yes` approves automatically), prints what it was allowed to touch and spent, verifies the signed receipt (**epitaph**), and removes its ephemeral `SUMMONR_HOME`. With no usable real model, it prints setup instructions and exits `8` (`backend_unavailable` in `--json`). Run `summonr demo --boundaries` to see the prompt-injection, budget-stop, and bound-commit scenario.

*(Output below from Gemma 4 26B on a local OpenAI-compatible server in a clone of the Summonr repo.)*

```console
$ summonr demo --model gemma/local-worker
SUMMONR DEMO · release notes for ~/code/summonr
30 commits, 2 authors, 384 files (counted in code)
Commit types: 10 other, 1 chore, 5 fix, 6 feat, 1 test, 6 docs, 1 bench

Model (gemma/local-worker) drafted a held write to RELEASE-NOTES.draft.md:

# Version 0.3.0 Release

## Highlights

- Renamed essence to mana
- Introduced organizational tree features including charters and scopes
- Added demo capabilities for model refusal and budget management
- Implemented per-provider output caps and attunement

## Fixes

- Improved system robustness regarding limits, migrations, and lock safety
- Refined grammar rules for keyword scopes and organizational charters
- Resolved issues with authority and evidence fundamentals
- Fixed flaky behavior in fake HTTP backends

This release introduces organizational tree structures, renames essence to mana, and improves system robustness and grammar precision.

Write this draft? [y/N]
Draft declined. No file written.
Allowed: read the git log of this repo; write one file (held). Nothing else.
Spent: 1 of 1 model requests, 950 tokens.
Receipt: verified.
Next: have your agent write a ritual for you → https://github.com/cold-iced-tea/summonr/blob/master/book/src/tutorial/03-your-agent-writes-one.md
```

### 2. Write your first ritual (and see the refusal before the grant)

Save `tidy-note.yaml` to read one note under `/home/me/notes`, ask a model to tidy it, and hold the write to `/home/me/tidy` for approval:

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
  - {reagent: file, action: read_text, on: {root: /home/me/notes}}
  - {reagent: file, action: write_text, on: {root: /home/me/tidy}}
mana: {requests: 1, tokens: 8000, time: 2m}
steps:
  - id: note
    operation: file.read_text
    arguments: {root: /home/me/notes, path: "${inputs.name}"}
  - id: tidy
    model:
      instructions: Fix spelling and formatting. Do not add or remove facts.
      prompt: "${steps.note.output.text}"
      schema:
        type: object
        additionalProperties: false
        required: [text]
        properties: {text: {type: string}}
  - id: save
    operation: file.write_text
    arguments: {root: /home/me/tidy, path: "${inputs.name}", text: "${steps.tidy.output.text}"}
    hold: true
return:
  saved: "${inputs.name}"
```

Save it to your local **grimoire** (ritual store) and run it **before** issuing any **grant** (your permission for one ritual to use one tool on one target):

```console
$ summonr inscribe tidy-note.yaml
$ summonr run tidy-note --arg name=monday.md --wait
summonr: ritual `tidy-note` requires authority it has not been granted:
  file.read_text on root=/home/me/notes
  file.write_text on root=/home/me/tidy
  to grant it:
    summonr allow tidy-note --from file --select read_text --on root=/home/me/notes
    summonr allow tidy-note --from file --select write_text --on root=/home/me/tidy
```

That ungranted run exits `4` (`not_authorized`) before touching files or calling the model. Create `/home/me/notes/monday.md` and `/home/me/tidy`, issue those two grants, rerun, permit the held write, and verify the receipt chain:

```bash
summonr allow tidy-note --from file --select read_text --on root=/home/me/notes
summonr allow tidy-note --from file --select write_text --on root=/home/me/tidy
summonr run tidy-note --arg name=monday.md --wait
summonr petition                      # inspect held write, full text, and SHA-256 digest
summonr petition permit PETITION_ID   # re-check digest and grants, then write
summonr verify                        # verify the epitaph receipt chain
```

Grants bind to the ritual's name **and content hash**: editing and re-inscribing pauses grants until you review the diff and confirm with `summonr allow tidy-note --confirm`.

### 3. Have your agent write one

Give Claude Code, Codex, Gemini, or any MCP client a named **familiar** (an agent identity with its own Ed25519 key):

```bash
summonr familiar new claude
summonr familiar allow claude tidy-note
claude mcp add --scope user summonr -- summonr mcp --name claude
```

Pass the same `--home PATH` to both CLI and `summonr mcp` if using a custom `SUMMONR_HOME`. Your agent can call only allowed rituals and draft new rituals via `propose_ritual`—it cannot grant itself permissions or accept proposals. You inspect (`summonr proposal show ID`) and accept once (`summonr proposal accept ID`), and accepted rituals start with zero grants ([Chapter 3: Have your agent write one](book/src/tutorial/03-your-agent-writes-one.md)).

## Where to go next

1. **[The Tutorial](book/src/tutorial/index.md)** — Step Zero isolates your agent; then ten short chapters, one idea each, ending in [Chapter 10: Your vizier](book/src/tutorial/10-your-vizier.md) where you name your own familiar. *(Naming, rituals, and MCP work today; the always-on vizier host, triggers, persistent memory, recurring **mana pool**, and **cantrips** are **next** — see [What is not built yet](book/src/not-built-yet.md).)*
2. **[Koans](book/src/koans/index.md)** — small broken rituals under `examples/koans/` you fix while the compiler and refusals teach you.
3. **[By example](book/src/examples/index.md)** — short, complete rituals drawn from `examples/`.
4. **[The Reference](book/src/introduction.md)** — [Language](book/src/language/ritual-format.md), [Reagents](book/src/reagents/file.md), [Core & config](book/src/runtime/config.md), [CLI](book/src/cli-mcp/cli.md), [MCP](book/src/cli-mcp/mcp.md), and [For agents (`AGENTS.md`)](book/src/start/for-agents.md).
5. **The eight schools — built today:**
   - **[Conjuration, the art of calling helpers](book/src/schools/conjuration/index.md)** — familiars, sessions, pacts, reliquaries, and external MCP/Wasm tools *(always-on vizier is next)*.
   - **[Abjuration, the study of wards](book/src/schools/abjuration/index.md)** — grants, petitions, mana, fences, RBAC, org charters, and agent isolation.
   - **[Divination, the art of seeing](book/src/schools/divination/index.md)** — workbench, `scry`, desktop, audit log, chain marks, and `verify`.
   - **[Necromancy, the art of raising the dead](book/src/schools/necromancy/index.md)** — records, receipts, cassettes/replay, `revive`/`recast`, and `glean` *(dataset export is next)*.
   - **[Alchemy, the craft of testing and refining](book/src/schools/alchemy/index.md)** — `compile`, drills, assays, experiments (`sweep`/`judge`/`weigh`), and `attune`.
6. **The eight schools — next:**
   - **[Evocation, the art of calling forth](book/src/schools/evocation/index.md)** *(next)* — shared jobs, multi-stage rites, and `listen` ship today; triggers, schedules, and webhooks are next.
   - **[Enchantment, the craft of imbuing](book/src/schools/enchantment/index.md)** *(next)* — example banks, prompt tuning against assays, and distillation/LoRA.
   - **[Transmutation, the art of change](book/src/schools/transmutation/index.md)** *(next)* — agent proposals ship today; evidence-backed escalation, model → code, and cantrips are next.

## What Summonr enforces—and what it does not

- **Per-run mana, not an agent's whole chat loop.** **Mana** caps `requests`, `tokens`, `cost`, `time`, `tool_calls`, and `items` per Summonr run (including `retry: 1..5` and `fallback:` blocks falling back to another model or deterministic step), stopping as `exhausted` (exit `10`). It does not cap an agent's own conversation with its model provider ([Mana](book/src/tutorial/05-mana.md), [Composition](book/src/tutorial/09-composition.md)).
- **Same-user agents with shell access.** The local core authenticates `core.sock` by OS user credentials. **An agent with a shell running as your OS user can talk directly to `core.sock` (or read key files) and act as you.** Familiar bounds hold under **MCP only (no shell)**, a **separate OS user**, or a **sandbox/container** isolated from `core.sock` and Summonr's config/state directories ([Isolating your agent](book/src/start/agent-isolation.md)).
- **Opt-in holds & path safety.** Granted writes without `hold: true` run immediately ([Authority](book/src/schools/abjuration/authority.md)). `file` and `sight` open every component under `root` with `O_NOFOLLOW`, blocking `..`, absolute paths, and symlinks ([`file`](book/src/reagents/file.md)).
- **Receipts, audit log, and limits.** Every started run commits an epitaph and `summon.finished` audit row in one SQLite transaction; administrative mutations (inscriptions, grants, operators, RBAC, config loads, exports, pruning, and auth/RBAC refusals) go to `audit_log`. Detecting whole-DB rollback or tail truncation requires an external anchor (`summonr chain mark`, peer `witness`, or RFC 3161 TSA). Summonr has not undergone a third-party security audit or compliance certification ([Audit log](book/src/schools/divination/audit-and-evidence.md), [What Summonr does not claim](book/src/schools/abjuration/limits.md)).

## License

[Apache License 2.0](LICENSE).
