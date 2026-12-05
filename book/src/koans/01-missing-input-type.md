# Koan 01: Missing input type

**Goal:** Fix the input declaration in `examples/koans/01-missing-input-type/ritual.yaml` so `koan-01` compiles and passes its drill.

## Run it broken

```console
$ summonr compile examples/koans/01-missing-input-type/ritual.yaml
summonr: definition does not satisfy its contract: step lines: argument `text` for `data.split` has type object, expected string
```

## Hint

In `inputs:`, `note: {}` declares an empty object instead of a string. Give `note` an explicit `{type: string}`.

## Verify your fix

```console
$ summonr inscribe examples/koans/01-missing-input-type/ritual.yaml --replace
$ summonr drill koan-01 --against examples/koans/01-missing-input-type/check.drill.yaml
✓ counts-two-lines
1 passed, 0 failed
```

**Concept:** [Types](../language/types.md) and [Ritual format](../language/ritual-format.md).

Next: [Koan 02: Schema mismatch](02-schema-mismatch.md).
