# Koan 03: Mana too small

**Goal:** Raise the **mana** (per-run budget) ceiling in `examples/koans/03-mana-too-small/ritual.yaml` so all three notes in the `each` loop finish instead of stopping as `exhausted` (exit `10`).

## Run it broken

```console
$ summonr inscribe examples/koans/03-mana-too-small/ritual.yaml
$ summonr drill koan-03 --against examples/koans/03-mana-too-small/check.drill.yaml
✕ three-notes-complete: unused scripted answers: `classify` (1); expected outcome returned, got exhausted (mana exhausted: request limit of 2 reached); model_calls: expected 3, got 2
0 passed, 1 failed
```

## Hint

`mana:` sets `requests: 2`, but the loop processes 3 items. Raise `requests` to `3` (or higher).

## Verify your fix

```console
$ summonr inscribe examples/koans/03-mana-too-small/ritual.yaml --replace
$ summonr drill koan-03 --against examples/koans/03-mana-too-small/check.drill.yaml
✓ three-notes-complete
1 passed, 0 failed
```

Then run all three notes against a real model:

```bash
THREE=$'DB disk at 96%\nReview PR #42\nBackup failed'
summonr run koan-03 --model ollama/qwen3:4b --arg raw_notes="$THREE" --wait
```

**Concept:** [Mana](../tutorial/05-mana.md) and [Outcomes and exit codes](../language/outcomes.md).

Next: [Koan 04: Missing grant](04-missing-grant.md).
