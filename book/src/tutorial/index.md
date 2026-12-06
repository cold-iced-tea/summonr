# Tutorial: build your first familiar

> *I clasped my heart's companion to me, and felt myself clasped. I felt myself clasped, and clasped my heart's companion to me.*
>
> — Gene Wolfe, *The Book of the New Sun*

This tutorial assumes you have cleared [The Asylum](../asylum/index.md) and already know how `compile`, `inscribe`, `allow`, `mana`, `petition`, and `verify` work—it does not re-explain those basics. Here you build `morning-brief` alongside an AI agent and assemble your first **familiar** (a named agent identity with its own key and an allowlist of rituals over MCP).

> **If your agent shares your OS user and shell, Summonr's wards bind the rituals it runs, not the agent itself.**

## Step Zero: isolate your agent before Chapter 1

Before running Chapter 1, set up the real boundary so your agent cannot reach your `core.sock` or key files (see [Isolating your agent (Step Zero)](../start/agent-isolation.md)):

- **Option A — MCP only, no shell (recommended):** create a familiar (`summonr familiar new builder`) in a temporary `SUMMONR_HOME` and connect your agent over `summonr --home "$SUMMONR_HOME" mcp --name builder` with shell disabled. Your agent uses MCP tools (`compile_ritual`, `propose_ritual`, `preview_ritual`, `run_ritual`, `drill_ritual`, `record_ritual`, `replay_ritual`, `get_record`, `list_held_actions`); **you** run `proposal accept`, `familiar allow`, `allow`, `--confirm`, `petition permit`, and `assay --baseline` in your own terminal.
- **Option B — Separate OS user or container:** run your shell-capable agent as a separate OS user (or container) that cannot access your `$SUMMONR_HOME` (`chmod 700`). Your agent writes YAML and runs `summonr compile` offline (or tests in its own throwaway `SUMMONR_HOME`), and hands files to **you** to `inscribe`, `allow`, and `permit` in your `SUMMONR_HOME`.

Point your agent at [For agents](../start/for-agents.md) before starting. Every command also stays visible on each page so you can run the tutorial by hand without an agent.

## Why it ends with a named familiar

Summonr is built for trust escalation: start with deterministic code and zero permissions, add one bounded model call at a time, and widen authority only after you have tests and receipts. In Chapter 10 you build your first familiar: a named familiar with its own key and an allowlist of two rituals over MCP.

> **Not built yet:** Scheduled triggers, the persistent familiar host, persistent familiar memory, **cantrips** (approved fixes a familiar can apply on its own), and a recurring **mana pool** are not built yet. Chapters 1–10 run end to end on today's binary (`summonr 0.3.0`); Chapter 10 marks the unbuilt pieces explicitly. See [What is not built yet](../not-built-yet.md).

## Before you start

1. **Isolate your agent** (separate OS user or MCP-only; see [Isolating your agent](../start/agent-isolation.md)).
2. **Bring a model.** The tutorial YAML files use `ollama/qwen3:4b` (run `ollama pull qwen3:4b` once). If you use a different local OpenAI-compatible server or Anthropic, pass `--model <provider>/<model>` on `summonr run` or change `model:` in the YAML (see [Install and `summonr demo`](../start/install.md)).
3. **Isolate your state** in a temporary `SUMMONR_HOME` so your real **grimoire** (store of saved rituals) stays untouched:

```bash
export SUMMONR_HOME="$(mktemp -d)"
```

Every pasted model output in Chapters 2–10 comes from a real run on `summonr 0.3.0` against Gemma 4 26B on a local OpenAI-compatible server (`gemma/local-worker`); you can reproduce every chapter with `ollama/qwen3:4b` (phrasing and token counts vary slightly by model, while structure, outcomes, and exit codes match). *(The tutorial uses readable command spellings like `inscribe`, `run`, `allow`, `petition`, `verify`; Summonr accepts both keyword and flag spellings—see [CLI reference](../cli-mcp/cli.md).)*

## Chapters

1. [A ritual with no model](01-first-ritual.md) — inputs, steps, pure `data` operations, `compile`, `rehearse`, `run`
2. [Grants: refused before you allow](02-grants.md) — reagents, scopes, deny-by-default refusal (exit `4`), `allow`, and `--confirm` after an edit
3. [Have your agent write one](03-your-agent-writes-one.md) — Ed25519 familiar identity, MCP tools, `propose_ritual`, and owner-only acceptance
4. [Asking a model](04-asking-a-model.md) — model steps, JSON schemas, and `abstain_if`
5. [Mana](05-mana.md) — hard per-run limits, compile-time `requests: 0`, and `exhausted` runs with partial results
6. [Petitions](06-petitions.md) — `hold: true`, `petition`, `permit`, `deny`, and stale targets
7. [Receipts and records](07-receipts.md) — epitaphs, `verify`, export, elegies, and ledgers
8. [Testing](08-testing.md) — drills, record and replay (`--strict` / `drifted`), and assays with baselines
9. [Composition](09-composition.md) — child rituals, `each`, `if`, `retry`, `fallback`, and shared mana
10. [Your first familiar](10-your-first-familiar.md) — naming your familiar, its own key, allowlist of rituals over MCP, and what comes next

After Chapter 10, continue to [After the tutorial: trust escalation](../after-the-tutorial.md), or practice fixing broken rituals in [Koans](../koans/index.md).
