# Trial 5: Holds

> *What good is power when you're too wise to use it?*
>
> — Ursula K. Le Guin, *A Wizard of Earthsea*

**Goal:** `examples/asylum/05-holds/ritual.yaml` (`asylum-05`) holds two writes to `/tmp/asylum-05/out`: `keep.txt` and `drop.txt`. Inspect both petitions, **permit** `keep.txt`, and **deny** `drop.txt`.

## What to do

1. Prepare `/tmp/asylum-05/out`, inscribe `asylum-05`, grant `file.write_text` on `root=/tmp/asylum-05/out`, and run it:
   ```bash
   mkdir -p /tmp/asylum-05/out
   summonr inscribe examples/asylum/05-holds/ritual.yaml
   summonr allow asylum-05 --from file --select write_text --on root=/tmp/asylum-05/out
   summonr run asylum-05 --wait
   ```
   *(Before deciding both petitions, `python3 examples/asylum/05-holds/check.py` fails because `keep.txt` does not exist yet and 2 petitions are pending.)*
2. Run `summonr petition`, read the `Arguments` of each pending petition, permit the one targeting `keep.txt`, and deny the one targeting `drop.txt`.

## Check (don't move on until this passes)

```console
$ python3 examples/asylum/05-holds/check.py
PASS: keep.txt exists, drop.txt absent, 0 pending petitions
```

<details>
<summary>Hint</summary>

Use `summonr petition` to find both `p-…` IDs, then run `summonr petition permit <KEEP_ID>` and `summonr petition deny <DROP_ID>`.

</details>

Next: [Trial 6: Receipts](06-receipts.md).
