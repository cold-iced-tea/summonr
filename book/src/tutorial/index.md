# Tutorial: build your vizier

This tutorial builds one **ritual** (a saved YAML procedure), `morning-brief`, from scratch. It assumes you are working **with an AI agent** (Claude Code, Codex, Gemini, or another assistant) alongside you.

## How the two-player workflow works

Each chapter splits the work the same way Summonr splits trust:

- **Your agent builds:** every chapter has a **Hand this to your agent** block—a self-contained task your agent can execute with `--json` (drafting YAML, compiling, rehearsing, running, fixing errors). Point your agent at [For agents](../start/for-agents.md) first.
- **You hold authority:** every owner-only decision (`allow`, `allow --confirm`, `petition permit`/`deny`, `familiar allow`, accepting proposals) sits in a **You do this yourself** section. If your agent has a shell running as your OS user, it *could* run those commands too—do not let it (see [issue #35](https://github.com/cold-iced-tea/summonr/issues/35)). That split is the lesson.
- **You verify the checkpoint:** every chapter ends with a one- or two-line checkpoint you check before moving on. Every command also stays visible on the page so you can run the tutorial by hand without an agent.

## Why it ends with a named familiar

Summonr is built for trust escalation: start with deterministic code and zero permissions, add one bounded model call at a time, and widen authority only after you have tests and receipts. By Chapter 10, your `morning-brief` ritual is ready to hand to your own named resident familiar—your **vizier**.

> **Not built yet:** Scheduled triggers, the persistent familiar host, **cantrips** (approved fixes a familiar can apply on its own), and a recurring **mana pool** are not built yet. Chapters 1–9 run end to end on today's binary; Chapter 10 marks the unbuilt pieces explicitly. See [What is not built yet](../not-built-yet.md).

## Before you start

1. **Bring a model.** The tutorial YAML files use `ollama/qwen3:4b` (run `ollama pull qwen3:4b` once). If you use a different local OpenAI-compatible server or Anthropic, pass `--model <provider>/<model>` on `summonr run` or change `model:` in the YAML (see [Install and connect a model](../start/install.md)).
2. **Isolate your state** in a temporary `SUMMONR_HOME` so your real **grimoire** (store of saved rituals) stays untouched:

```bash
export SUMMONR_HOME="$(mktemp -d)"
```

Every pasted model output in Chapters 2–8 comes from a real run against Gemma 4 26B on a local OpenAI-compatible server (`gemma/local-worker`); your phrasing and token counts will differ slightly with `ollama/qwen3:4b` or another model, while the structure, outcomes, and exit codes match.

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
