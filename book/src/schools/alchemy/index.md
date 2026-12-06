# Alchemy, the craft of testing and refining

> *Faith is the truth of passion. Since no passion is more true than another, faith is the truth of nothing.*
>
> — R. Scott Bakker

Alchemy is how you prove a ritual works before granting it authority—and catch regressions when models, prompts, or providers change underneath you.

## Built today

- **Static checking & dry runs:** `summonr compile` (offline type, template, and `mana.requests: 0` verification) and `summonr rehearse` (effect plan, mana, and missing grants without running).
- **[Drills](drills.md):** offline scripted unit tests (`drill`/`cases`, exit `14` on case failure) with simulated writes.
- **[Assays and drift](assays.md):** score a ritual on a real model against labeled cases or a pure **touchstone** ritual, record explicit owner `--baseline`s, and catch accuracy/abstention/fingerprint drift (`0`/`12`/`13`).
- **[Experiments and gleaning](experiments.md):** multi-variant parameter sweeps (`sweep`/`experiment`, `judge`/`score`, `weigh`/`rank`) and sampling real runs (`glean`/`sample`).
- **[Attune](attune.md):** live provider probes (`attune`/`probe`) verifying OpenAI-compatible and Ollama `schema`, `seed`, and `output_cap` behavior.
- **Test runner reagent:** deterministic repository test execution via [`trial`](../../reagents/trial.md).

## Next (not built yet)

- **Attunement probes for Anthropic and `kind: command` providers** — see [What is not built yet](../../not-built-yet.md).
