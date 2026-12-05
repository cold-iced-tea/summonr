# Koan 02: Schema mismatch

**Goal:** Fix the JSON Schema in `examples/koans/02-schema-mismatch/ritual.yaml` so a model's string `reason` validates instead of failing as `invalid` (exit `11`).

## Run it broken

```console
$ summonr inscribe examples/koans/02-schema-mismatch/ritual.yaml
$ summonr drill koan-02 --against examples/koans/02-schema-mismatch/check.drill.yaml
✕ string-reason-validates: expected outcome returned, got invalid (invalid output: step classify: output.reason: expected integer); result.priority: `priority` has no field `priority`
0 passed, 1 failed
```

## Hint

The instructions ask the model for a short sentence in `reason`, but `schema.properties.reason` requires `{type: integer}`. Change `reason` to `{type: string}`.

## Verify your fix

```console
$ summonr inscribe examples/koans/02-schema-mismatch/ritual.yaml --replace
$ summonr drill koan-02 --against examples/koans/02-schema-mismatch/check.drill.yaml
✓ string-reason-validates
1 passed, 0 failed
```

Then run it against a real model (swap `--model` for your configured provider; pasted output from Gemma 4 26B):

```console
$ summonr run koan-02 --model ollama/qwen3:4b --arg note="Production database disk is at 96%." --wait
{
  "priority": "urgent",
  "reason": "A production database nearing full disk capacity poses an immediate risk of system failure and data corruption."
}
* ELEGY AT REST (returned) · 00:00 · 1 requests · 91 tokens
```

**Concept:** [Schemas](../language/schemas.md) and [Outcomes and exit codes](../language/outcomes.md).

Next: [Koan 03: Mana too small](03-mana-too-small.md).
