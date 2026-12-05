# Koan 05: Use code, not a model

**Goal:** Replace the model step in `examples/koans/05-use-code-not-model/ritual.yaml` with pure `data` operations so `koan-05` compiles under `mana: {requests: 0}` and counts non-empty lines deterministically.

## Run it broken

```console
$ summonr compile examples/koans/05-use-code-not-model/ritual.yaml
summonr: definition does not satisfy its contract: step total: reachable model step cannot run when `mana.requests` is 0; remove the model step or raise `mana.requests`
```

## Hint

Counting lines is deterministic code, not model judgment. Remove `model:`, declare `reagents: {data: {select: [split, filter, count]}}`, split `inputs.raw_notes` on `"\n"`, filter `trim(item) != ''`, and count the result with `data.count`.

## Verify your fix

```console
$ summonr inscribe examples/koans/05-use-code-not-model/ritual.yaml --replace
$ summonr drill koan-05 --against examples/koans/05-use-code-not-model/check.drill.yaml
✓ pure-line-count
1 passed, 0 failed
```

**Concept:** [The `data` standard library](../language/data.md) and [Ritual format](../language/ritual-format.md).

Next: browse complete recipes in [By example](../examples/index.md).
