# Experiments and gleaning

Beyond single-version assays, Summonr provides **experiments** (`sweep`, `judge`, `weigh`) to compare models, settings, or ritual variants systematically, and **gleaning** (`glean` / `sample`) to turn real production runs into new assay cases.

## Experiments: `sweep`, `judge`, and `weigh`

| Keyword spelling | Plain spelling | Purpose |
| --- | --- | --- |
| `summonr sweep TARGET` | `summonr experiment TARGET` | Run a parameter sweep across models, settings, or cases |
| `summonr judge TARGET` | `summonr score TARGET` | Score an experiment's trials against expected outputs or a pure **touchstone** ritual |
| `summonr weigh TARGET` | `summonr rank TARGET` | Rank variants within an experiment or compare two experiments |

All three accept `--json` (`returning json`) and run through the core so every trial is recorded as a normal summon with full usage, outcome, and ledger evidence.

## Gleaning real cases (`glean` / `sample`)

Hand-written assay fixtures drift away from real inputs over time. **Gleaning** samples real past runs of a ritual as unlabeled cases that you can review, label, and fold into your assay set:

```bash
summonr glean morning-brief 10 --against morning-brief.assay.yaml
# Plain spelling:
summonr sample morning-brief 10 --against morning-brief.assay.yaml --json
```

Gleaned cases are emitted without `expect` values so you inspect and label them explicitly before adding them to a baseline assay set (assays refuse unlabeled cases).

Next: [Attune](attune.md) · Back to [Alchemy, the craft of testing and refining](index.md).

---

*Replaces `concepts/evaluation.md` and the gleaning section of `concepts/assays.md`.*
