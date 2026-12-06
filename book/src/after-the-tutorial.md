# After the tutorial: trust escalation

> *Where no paths exist, a man strays only when he misses his destination. There is no crime, no transgression, no sin save foolishness or incompetence, and no obscenity save the tyranny of custom.*
>
> — R. Scott Bakker, *The Darkness That Comes Before*

Summonr is a **trust escalation** platform. You start as bounded as you can—pure deterministic code, `mana.requests: 0`, zero grants, `hold: true` on every write—and widen authority only when your own records and tests justify it.

## What you can do today

1. **Measure quality before widening anything (`assay`).**
   Grow Chapter 8's 3-case toy set into a labeled assay set of 20+ real cases (gleaned with `summonr glean` so the 95% confidence interval narrows) and record a baseline on your real model (`summonr assay morning-brief --against set.yaml --baseline`). Watch accuracy, abstention rate, and backend fingerprints over time. See [Assays and drift](schools/alchemy/assays.md).
2. **Lock down regressions offline (`--record` and `--replay --strict`).**
   Record representative live runs to cassettes and replay them with `--strict` in CI so unexpected prompt or branch changes fail as `drifted` (exit `12`) before reaching production. See [Cassettes](schools/necromancy/cassettes.md).
3. **Remove a `hold: true` only when the record justifies it.**
   Once receipts (`summonr record`, `summonr verify`) and assays show a write step is consistently safe within its granted scope:
   - Edit the ritual YAML to remove `hold: true` on that step.
   - Re-inscribe with `summonr inscribe morning-brief.yaml --replace`. Summonr automatically **suspends** all standing grants because the content hash changed.
   - Review the structural diff (`summonr allow morning-brief --confirm`) and explicitly confirm the new hash (`summonr allow morning-brief --confirm --hash <NEW_HASH>`).
   - If you ever regret widening it, add `hold: true` back or withdraw the grant with `summonr disallow`.
4. **Tighten `mana` from observed usage.**
   Inspect real token and latency counts in `summonr record` and `summonr assay` (for example, `morning-brief` used ~114 tokens per note on Gemma 4 26B). Lower `mana.tokens`, `mana.requests`, `mana.time`, and `mana.cost` to match observed bounds so a runaway prompt or loop stops early as `exhausted` (exit `10`).

## Next (not built yet)

> **Not built yet:**
> - **Automated evidence-backed escalation proposals:** Summonr suggesting when a held write has enough clean history to remove `hold: true`—or proposing tighter mana ceilings from observed runs—as an explicit owner-reviewed proposal.
> - **Cantrips and the recurring mana pool:** approved bounded fixes a familiar can run autonomously under a recurring budget across invocations.
>
> See [What is not built yet](not-built-yet.md) for the full list.
