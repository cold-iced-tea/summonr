# Trial 1: Steps

> *Yet such is oft the course of deeds that move the wheels of the world: small hands do them because they must, while the eyes of the great are elsewhere.*
>
> — J.R.R. Tolkien, *The Lord of the Rings*

**Goal:** Fix `examples/asylum/01-steps/ritual.yaml` (`asylum-01`) so it ignores blank lines and `#` comments and returns the exact count using only pure `data` operations (`mana.requests: 0`).

## What to do

1. Inscribe the starting file and run its drill—watch it fail:
   ```bash
   summonr inscribe examples/asylum/01-steps/ritual.yaml
   summonr drill asylum-01 --against examples/asylum/01-steps/check.drill.yaml
   ```
   *(Shipped failure: exit `14` — `result.count: expected 3, got 6`.)*
2. Edit `examples/asylum/01-steps/ritual.yaml` to filter out blank lines and lines starting with `#` before counting, keeping `mana.requests: 0`.
3. Re-inscribe (`--replace`) and re-run the drill.

## Check (don't move on until this passes)

```console
$ summonr inscribe examples/asylum/01-steps/ritual.yaml --replace
$ summonr drill asylum-01 --against examples/asylum/01-steps/check.drill.yaml
✓ ignores-blank-and-comments
1 passed, 0 failed
```

<details>
<summary>Hint</summary>

Insert a `data.filter` step between `lines` and `total` with `predicate: "trim(item) != '' and not starts_with(trim(item), '#')"`, then pass `${steps.clean.output}` to `data.count`. See [The `data` standard library](../language/data.md).

</details>

Next: [Trial 2: A model step](02-model-step.md).
