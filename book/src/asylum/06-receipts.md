# Trial 6: Receipts

> *A man would know the end he goes to, but he cannot know it if he does not turn, and return to his beginning, and hold that beginning in his being. If he would not be a stick whirled and whelmed in the stream, he must be the stream itself, all of it, from its spring to its sinking in the sea.*
>
> — Ursula K. Le Guin, *A Wizard of Earthsea*

**Goal:** Run `examples/asylum/06-receipts/ritual.yaml` (`asylum-06`), export its signed **epitaph** (receipt), create a tampered copy, and confirm `summonr verify --key` passes (`0`) on the original and fails (`15`) on the tampered copy.

## What to do

1. Inscribe and run `asylum-06`, then export epitaph `#1` to `receipt.json`:
   ```bash
   summonr inscribe examples/asylum/06-receipts/ritual.yaml
   summonr run asylum-06 --arg items=a,b,c --wait
   summonr receipt export 1 1 receipt.json
   ```
2. Copy `receipt.json` to `tampered.json` and change one word inside the recorded body (for example `returned` → `abstained`).
3. Verify both files with the check script (which reads your core's public key from `summonr identity` and runs `summonr verify FILE --key ed25519:KEY`).

## Check (don't move on until this passes)

```console
$ python3 examples/asylum/06-receipts/check.py receipt.json tampered.json
PASS: original verified (exit 0) and tampered copy rejected (exit 15)
```

<details>
<summary>Hint</summary>

Create the tampered copy with `sed 's/returned/abstained/' receipt.json > tampered.json`. Passing `receipt.json` twice fails the check because both exit `0`.

</details>

Next: [Trial 7: The boss](07-boss.md).
