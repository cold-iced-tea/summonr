# Trial 4: Mana

> *To light a candle is to cast a shadow...*
>
> — Ursula K. Le Guin, *A Wizard of Earthsea*

**Goal:** `examples/asylum/04-mana/ritual.yaml` (`asylum-04`) hits its 2-request **mana** ceiling (`exhausted`, exit `10`) because it sends blank lines and `#` comments to the model. Fix the ritual so it does less work—**do not raise `mana.requests`**.

## What to do

1. Inscribe `asylum-04` and run the check—watch it fail:
   ```bash
   summonr inscribe examples/asylum/04-mana/ritual.yaml
   python3 examples/asylum/04-mana/check.py
   ```
   *(Shipped failure: `exhausted` — `mana exhausted: request limit of 2 reached`.)*
2. Edit `examples/asylum/04-mana/ritual.yaml` so blank lines and `#` comments are filtered out in pure code before the `each:` loop, leaving `mana.requests: 2` untouched.
3. Re-inscribe (`--replace`), run the check, and run once against your real model.

## Check (don't move on until this passes)

```console
$ summonr inscribe examples/asylum/04-mana/ritual.yaml --replace
$ python3 examples/asylum/04-mana/check.py
PASS: asylum-04 mana.requests unchanged (2) and drill passed

$ summonr run asylum-04 --model ollama/qwen3:4b --arg raw_notes=$'# morning inbox\nDB disk at 96%\n\nReview PR #42' --wait
# Must exit 0 with outcome `returned` and `2 requests`
```

<details>
<summary>Hint</summary>

Add a `data.filter` step (`predicate: "trim(item) != '' and not starts_with(trim(item), '#')"`) between `lines` and `triaged`, and loop `each: note in steps.clean.output`.

</details>

## What mana prices

Mana prices inference and contact with the world: model `requests`, `tokens` and `cost`, and `tool_calls` for operations that read or write (verifications count too). Pure code is free. A `data.*` step spends no `tool_calls` and no `items`, wherever it runs: inside `data.map`, `data.filter` and `data.fold`, inside `each`, `if`, `fallback` and `finally`, and inside child rituals. No declared price (`costs:`) or pool applies to it. That is why this trial's fix works: filtering in pure code costs nothing, and only the model calls that remain spend.

An `each` iteration spends an item only when its body can do something that is not pure (a model step, an operation that is not pure, or a child ritual that is not wholly pure). The effect listing says which, on the `each` itself:

```console
  triaged                                pure              each · deterministic
                                         ↳ each iteration spends one item
```

Pure work is still bounded:

- **Time.** `mana.time` applies to everything, pure work included. A ritual that sets no `mana.time` gets the owner's `limits.run_time` from `config.yaml` (default `10m`), so every run ends. Collections (`data.map`, `data.filter`, `data.fold`) check it before every value, so even a slow predicate stops within one value's work, and the message names the step: `mana exhausted: time limit reached (limits.run_time; the ritual sets no mana.time) in step slow`.
- **Data.** Every `data.*` value is capped by `limits.data_bytes` (1 MiB by default), so no single value, and no single predicate evaluation over one, grows without bound. A loop with a pure body spends no items, so it is also bounded by what it records, whether or not the ritual sets `mana.time`: its results, and those of every loop nested inside it, may not pass `limits.data_bytes`. Past that the run stops as `invalid` and says so; raise `limits.data_bytes`, keep less of each item with `keep:`, or narrow the list first.

```yaml
# config.yaml (owner only)
limits:
  data_bytes: 1048576
  run_time: 10m
```

A Wasm tool counts as pure only in a sealed sandbox: the default `wasmtime` runner with no `preopen_dirs`. Declared `pure` with host access, it is treated as a write and spends like one.

When a run is exhausted, its message names the top spenders, by step:

```text
mana exhausted: tool call limit reached (60); most spent by checks/on_disk (23), meta (1)
```

Next: [Trial 5: Holds](05-holds.md).
