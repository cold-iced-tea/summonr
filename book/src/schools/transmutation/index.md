# Transmutation, the art of change

> *I live my life in widening circles that reach out across the world.*
>
> — Rainer Maria Rilke, *Book of Hours*

Transmutation is how rituals evolve safely over time—from human-reviewed drafts to tighter budgets, fewer manual holds, and eventually turning proven model steps into deterministic code. Every change stays an explicit, owner-approved transition.

## Built today

- **Agent-authored proposals (`propose_ritual` → `summonr proposal`):** a named familiar can draft a new ritual over MCP; the core computes a deterministic static review (`summonr proposal show ID`), and the owner decides `proposal accept` or `proposal reject`. Accepted proposals always start with **zero grants** ([Chapter 3: Have your agent write one](../../tutorial/03-your-agent-writes-one.md)).
- **Manual trust escalation:** inspect receipts and assays, edit the ritual to remove `hold: true` or tighten `mana`, re-inscribe with `--replace`, review the structural diff (`summonr allow NAME --confirm`), and confirm the new hash ([After the tutorial: trust escalation](../../after-the-tutorial.md)).

## Next (not built yet)

> *If people reach perfection they vanish, you know.*
>
> — T.H. White, *The Once and Future King*

> **Not built yet:** The features below are planned next and are **not implemented** in today's binary (see [What is not built yet](../../not-built-yet.md)):
> - **Evidence-backed escalation proposals:** Summonr proposing to remove a `hold: true` or tighten `mana` once run and assay history justify it, queued for owner approval.
> - **Model step → code transmutation:** turning a proven, repeatable model step into deterministic pure `data.*` code verified against the original ritual's assay set.
> - **Cantrips:** promoting a fix the owner has approved once or twice into a bounded, standing fix a familiar can apply on its own from its mana pool.
