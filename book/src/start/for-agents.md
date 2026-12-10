# For agents (`AGENTS.md`)

> *Make your ego porous. Will is of little importance, complaining is nothing, fame is nothing. Openness, patience, receptivity, solitude is everything.*
>
> — Rainer Maria Rilke

Read this page if you are an AI agent (Claude Code, Codex, Gemini, or another assistant) helping a human build, test, or run Summonr rituals.

> **If your agent shares your OS user and shell, Summonr's wards bind the rituals it runs, not the agent itself.** See [Isolating your agent (Step Zero)](agent-isolation.md).

## The split: you build, the human holds authority

How you work depends on how the human isolated you:

- **MCP-only (no shell, recommended):** call `compile_ritual`, `drill_ritual` with `definition` (a sealed drill of the draft) and `propose_ritual` to draft, test and submit rituals (you cannot inscribe directly); once the human runs `proposal accept` and `familiar allow`, call `preview_ritual`, `run_ritual`, `drill_ritual`, `record_ritual`, `replay_ritual`, `get_record`, and `list_held_actions`.
- **Separate OS user / container shell:** write YAML files, run `summonr compile` offline (or test in your own throwaway `SUMMONR_HOME`), and hand files or exact CLI commands to the human for their `SUMMONR_HOME`.
- **Stop and hand back to the human:** every authority decision—
  - `summonr proposal accept ...` / `reject` (and `inscribe` when the agent has no owner core access)
  - `summonr allow ...` and `summonr allow <ritual> --confirm --hash <hash>`
  - `summonr petition permit ...` and `summonr petition deny ...`
  - `summonr familiar new ...` and `summonr familiar allow ...`
  - recording a new assay baseline (`summonr assay ... --baseline`)

> **Do not cross the same-user shell boundary.** If you have a shell running as the same OS user as the human, the local core (`core.sock`, mode `0600`) authenticates by OS user credentials—so you technically *could* run `summonr allow` or `summonr petition permit` yourself (see [Isolating your agent](agent-isolation.md)). **Do not run owner-only commands.** Print the exact command and wait for the human to run it.

## Driving Summonr from the CLI

1. **Discover commands and flags:**
   ```bash
   summonr help --json
   ```
2. **Always pass `--json`** (word form `returning json`) when calling Summonr programmatically. Every command returns one JSON envelope:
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
   When `ok` is `false`, inspect `error.code` and `error.message` (and for `not_authorized`, `data.grant_commands` lists the exact `summonr allow` commands to hand to the human).
3. **Always pass `--wait`** on `summonr run` so the command blocks until the run finishes and returns the outcome and result.
4. **Use a temporary `SUMMONR_HOME`** when experimenting or following the tutorial (`export SUMMONR_HOME="$(mktemp -d)"`), and stop the core with `summonr core stop` when tearing down a temporary home.
5. **Check exit codes, not just stdout:** `0` = `returned` or `abstained`, `1` = unexpected error, `2` = invalid syntax/ritual/input, `3` = not found, `4` = `not_authorized` (hand grant commands to the human), `5` = state conflict (suspended grants, stale petition, or drift refused), `6` = `held` (the run ended with a write waiting for the human's approval; nothing failed), `7` = wait timeout (`await --within`), `8` = core or backend unavailable, `10` = `exhausted`, `11` = `failed`, `invalid` (schema violation), `cancelled`, `unverified`, `interrupted`, or storage failure, `12` = `drifted`, `13` = `inconclusive`, `14` = drill case failed, `15` = verification failed. See [Outcomes and exit codes](../language/outcomes.md).

## Driving Summonr over MCP

When connected as a named **familiar** (`summonr mcp --name <familiar>`), you authenticate with that familiar's Ed25519 key and see only the rituals the human allowed:

- **Inspect and test:** `list_rituals`, `describe_ritual`, `preview_ritual`, `simulate_ritual`, `compile_ritual`, `drill_ritual`
- **Run and read records:** `run_ritual`, `ritual_<name>`, `record_ritual`, `replay_ritual`, `check_run`, `get_record`, `stop_run`, `list_held_actions`
- **Propose new rituals:** `propose_ritual` (takes `{"definition": "<yaml>"}`; the human reviews and accepts it with `summonr proposal show` / `proposal accept`)

## Reference pages to read before writing YAML

- [Ritual format](../language/ritual-format.md) — top-level fields, `steps`, `each`, `if`, `retry`, `fallback`, `hold`
- [Types](../language/types.md), [Expressions](../language/expressions.md), [Templates](../language/templates.md)
- [The `data` standard library](../language/data.md) — pure built-in operations
- [Schemas and abstention](../language/schemas.md) — JSON Schema validation and `abstain_if`
- [Outcomes and exit codes](../language/outcomes.md) — every outcome, exit code, and JSON envelope field
- Reagents: [`file`](../reagents/file.md), [`http`](../reagents/http.md), [`git`](../reagents/git.md), [`gh`](../reagents/gh.md), [`mail`](../reagents/mail.md), [`cmd`](../reagents/cmd.md), [`sight`](../reagents/sight.md), [`trial`](../reagents/trial.md), [`mcp`](../reagents/mcp.md), [`wasm`](../reagents/wasm.md)
