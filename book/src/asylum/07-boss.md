# Trial 7: The boss

> *All's well that ends better.*
>
> — J.R.R. Tolkien, *The Lord of the Rings*

**Goal:** Defeat `examples/asylum/07-boss/ritual.yaml` (`asylum-07`)—one ritual combining a real model step, two file grants, a 2-request **mana** ceiling, a held write, and a verified receipt.

Like a good first boss, it beats you twice before you find the real fix:
1. **First attempt:** refused with exit `4` (missing grants).
2. **Second attempt** (after granting): dies with exit `10` (`exhausted`) because `#` comments and blank lines in `notes.txt` burn the 2 model requests.

## What to do

1. Prepare the input file and output directory, inscribe `asylum-07`, and run attempt 1:
   ```bash
   mkdir -p /tmp/asylum-07/in /tmp/asylum-07/out
   printf '# Monday inbox\nProduction DB disk at 96%%\n\nReview PR #42 before Friday\n' > /tmp/asylum-07/in/notes.txt
   summonr inscribe examples/asylum/07-boss/ritual.yaml
   summonr run asylum-07 --model ollama/qwen3:4b --wait
   ```
   *(Attempt 1 exits `4` — missing grants.)*
2. Grant `file.read_text` on `root=/tmp/asylum-07/in` and `file.write_text` on `root=/tmp/asylum-07/out`, then run attempt 2.
   *(Attempt 2 exits `10` — `mana exhausted: request limit of 2 reached`.)*
3. Inspect the failed run (`summonr record RUN_ID` and `summonr rehearse asylum-07`). Fix `examples/asylum/07-boss/ritual.yaml` so it filters out blank lines and `#` comments **without raising `mana.requests`**.
4. Re-inscribe (`--replace`), confirm your suspended grants (`summonr allow asylum-07 --confirm` → `--confirm --hash HASH`), run on your real model, permit the held `brief.md` petition, and verify the receipt chain.

## Check (don't move on until this passes)

```console
$ python3 examples/asylum/07-boss/check.py
PASS: asylum-07 boss defeated (mana.requests=2, brief.md applied, chain verified)
```

<details>
<summary>Hint</summary>

1. Add `data.filter` (`predicate: "trim(item) != '' and not starts_with(trim(item), '#')"`) between `lines` and `triaged`, looping over `steps.clean.output`.
2. Re-inscribing suspends your two grants—run `summonr allow asylum-07 --confirm` to see the diff and hash, then `summonr allow asylum-07 --confirm --hash <HASH>`.
3. Run `summonr run asylum-07 --model ollama/qwen3:4b --wait`, then `summonr petition` and `summonr petition permit <PETITION_ID>`.

</details>

You have cleared the Asylum. Move on to [Tutorial: build your first familiar](../tutorial/index.md).
