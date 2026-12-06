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

Next: [Trial 5: Holds](05-holds.md).
