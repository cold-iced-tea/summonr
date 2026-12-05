# Tutorial: build your vizier

This tutorial builds one **ritual** (a saved YAML procedure), `morning-brief`, from scratch. It assumes you are working **with an AI agent** (Claude Code, Codex, Gemini, or another assistant) alongside you.

## How the two-player workflow works

Each chapter splits the work the same way Summonr splits trust:

- **Your agent builds:** every chapter has a **Hand this to your agent** block—a self-contained task your agent can execute with `--json` (drafting YAML, compiling, rehearsing, running, fixing errors). Point your agent at [For agents](../start/for-agents.md) first.
- **You hold authority:** every owner-only decision (`allow`, `allow --confirm`, `petition permit`/`deny`, `familiar allow`, accepting proposals) sits in a **You do this yourself** section. **Before Chapter 1, run your agent as a separate OS user or give it Summonr over MCP only (no shell).** Same-user shell agents can reach `core.sock` and act as you; see [Isolating your agent](../start/agent-isolation.md) for the setup steps. That split is the lesson.
- **You verify the checkpoint:** every chapter ends with a one- or two-line checkpoint you check before moving on. Every command also stays visible on the page so you can run the tutorial by hand without an agent.

## Why it ends with a named familiar

Summonr is built for trust escalation: start with deterministic code and zero permissions, add one bounded model call at a time, and widen authority only after you have tests and receipts. In Chapter 10 you build the first version of your **vizier**: a named familiar with two rituals. The always-on coordinator it grows into is where Summonr is heading.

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
10. [Your vizier](10-your-vizier.md) — naming your familiar, charter, morning-brief + pending-brief capstone, and what comes next

After Chapter 10, continue to [After the tutorial: trust escalation](../after-the-tutorial.md), or practice fixing broken rituals in [Koans](../koans/index.md).

---

*Replaces `examples/index.md`.*
