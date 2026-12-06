# `lot` reagent

Core-provided, recorded random draws bound to the current run and step inputs.

`data.*` operations remain strictly pure and deterministic (no clock, no randomness). Random selection lives in `lot` as a non-pure `read` (`determinism: "random draw, recorded"`) so every draw is recorded in the run's evidence and in cassettes, and `summonr run --replay` reproduces the exact draw.

## Operations

| Operation | Effect | Purpose |
| --- | --- | --- |
| `lot.draw` | read | Draw `count` items without replacement using multi-source CSPRNG randomness bound to the run and inputs, optionally enforcing `distinct_by`. |

## Arguments and return shape

```yaml
- id: panel
  operation: lot.draw
  arguments:
    from: "${inputs.judges}"
    count: 5
    distinct_by: item.family   # optional expression over `item` and `index`
```

- **`from`** (required): non-empty list of candidate items (up to 10,000).
- **`count`** (required): positive integer number of items to draw without replacement.
- **`distinct_by`** (optional): pure expression over `item` (and `index`) computing a grouping key. No two drawn items share the same key. If fewer than `count` distinct groups exist, `lot.draw` fails with a clear error rather than relaxing the constraint.

Returns:

```json
{
  "drawn": ["..."],
  "seed": "<64-char SHA-256 hex>",
  "sources": ["os_csprng", "run_id", "step_inputs"]
}
```

## Multi-source randomness

Following Mowbray & Gollmann (*"Electing the Doge of Venice: analysis of a 13th Century protocol"*, IEEE CSF 2007), the draw seed combines multiple independent sources with domain-separated SHA-256 so the draw stays unpredictable as long as any one source is unpredictable:

1. **`os_csprng`** — 32 bytes from the OS CSPRNG (`getrandom`).
2. **`run_id`** — SHA-256 of the run's summon ID.
3. **`step_inputs`** — SHA-256 of the canonical JSON of the step's arguments, binding the draw to the candidate pool and constraints that already exist when the draw runs.

The core's `EntropySource` trait leaves a clean extension point for mixing additional independent sources (such as an external randomness beacon or a second operator's nonce).

## Authority, mana, and replay

- **No grant required:** `lot.draw` reads nothing outside the run, so it needs no entry under `requires:` or `summonr allow`.
- **Honest labeling:** `compile`, `rehearse`, and `satchel` list `lot.draw` as `effect: read` and `determinism: "random draw, recorded"`.
- **Mana:** counts against `mana.tool_calls`; spends zero model requests.
- **Evidence and cassettes:** the full `{drawn, seed, sources}` result is stored in the run's evidence and recorded in cassettes, so `--replay` and `--replay --strict` reproduce the exact panel offline.

Next: [`sight`](sight.md) · See [A panel of judges](../schools/alchemy/panel-of-judges.md).
