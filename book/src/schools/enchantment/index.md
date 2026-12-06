# Enchantment, the craft of imbuing

> *I want to be with those who know secret things or else alone.*
>
> — Rainer Maria Rilke

Enchantment is about using the data your runs leave behind ([Necromancy, the art of raising the dead](../necromancy/index.md)) to make your models and prompts sharper over time—always gated by an objective test.

> **The ward:** an enchanted model or prompt **must beat the original on your assays** before you promote it. Never swap a model or prompt on vibes alone.

## What you can do today

Direct model training is not built into Summonr yet, but you can already run structured prompt and model comparisons on your own real cases using [Alchemy, the craft of testing and refining](../alchemy/index.md):

```bash
# 1. Sample real runs into unlabeled cases, label them, and run an experiment sweep
summonr glean morning-brief 20 --against morning-brief.assay.yaml
summonr sweep experiment.yaml --json
summonr judge EXPERIMENT_ID --json
summonr weigh EXPERIMENT_ID --json
```

You can also attach versioned, content-hashed few-shot examples to a ritual with `bindings:` so every run records the exact examples it used.

## Next (not built yet)

> **Not built yet:** The stages below are planned next and are **not implemented** in today's binary (see [What is not built yet](../../not-built-yet.md)):
> 1. **Example banks from your approved runs:** automatically curating high-signal few-shot examples from `returned` runs and owner-permitted petitions.
> 2. **Prompt tuning against assays:** searching prompt and instruction variants scored against your pinned assay baseline.
> 3. **Distillation and LoRA adapters:** exporting labeled run datasets to train smaller, faster local models—admitted only when they beat the original on your assays.
