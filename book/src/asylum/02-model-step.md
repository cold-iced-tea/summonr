# Trial 2: A model step

> *For a word to be spoken, there must be silence. Before, and after.*
>
> — Ursula K. Le Guin, *A Wizard of Earthsea*

**Goal:** Fix `examples/asylum/02-model-step/ritual.yaml` (`asylum-02`) so the JSON schema matches the model's typed `low | medium | high` severity reply, then run it on your real model.

## What to do

1. Inscribe the starting file and run its drill—watch it fail as `invalid`:
   ```bash
   summonr inscribe examples/asylum/02-model-step/ritual.yaml
   summonr drill asylum-02 --against examples/asylum/02-model-step/check.drill.yaml
   ```
   *(Shipped failure: exit `14` — `expected outcome returned, got invalid (invalid output: step judge: output.severity: expected integer)`.)*
2. Fix the schema in `examples/asylum/02-model-step/ritual.yaml`, re-inscribe (`--replace`), pass the drill, and run it once against your real model (`--model ollama/qwen3:4b` or your configured provider).

## Check (don't move on until both pass)

```console
$ summonr inscribe examples/asylum/02-model-step/ritual.yaml --replace
$ summonr drill asylum-02 --against examples/asylum/02-model-step/check.drill.yaml
✓ accepts-high-severity
1 passed, 0 failed

$ summonr run asylum-02 --model ollama/qwen3:4b --arg note="Primary database is down and replicas are lagging." --wait
# Must exit 0 with outcome `returned` and a valid `severity` ("low" | "medium" | "high")
```

<details>
<summary>Hint</summary>

Change `severity: {type: integer}` under `schema.properties` to `severity: {type: string, enum: [low, medium, high]}`. See [Schemas](../language/schemas.md).

</details>

Next: [Trial 3: Grants](03-grants.md).
