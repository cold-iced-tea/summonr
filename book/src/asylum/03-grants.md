# Trial 3: Grants

> *But need alone is not enough to set power free: there must be knowledge.*
>
> — Ursula K. Le Guin, *A Wizard of Earthsea*

**Goal:** Run `examples/asylum/03-grants/ritual.yaml` (`asylum-03`), read the exit-`4` refusal, and grant **only** the exact scope required—nothing broader.

## What to do

1. Prepare the inbox file, inscribe `asylum-03`, and run it before granting anything:
   ```bash
   mkdir -p /tmp/asylum-03/inbox
   printf 'hello from asylum 03\n' > /tmp/asylum-03/inbox/note.txt
   summonr inscribe examples/asylum/03-grants/ritual.yaml
   summonr run asylum-03 --arg name=note.txt --wait
   ```
   *(Shipped failure: exit `4` — `ritual 'asylum-03' requires authority it has not been granted`.)*
2. Issue the exact `summonr allow` command for `file.read_text` on `root=/tmp/asylum-03/inbox`. Do **not** grant `--under /tmp/asylum-03` or extra actions—the check fails on any over-broad grant.

## Check (don't move on until this passes)

```console
$ python3 examples/asylum/03-grants/check.py
PASS: asylum-03 exact grant verified and run returned
```

*(The check verifies `summonr allow check asylum-03 --json` reports `ready: true`, verifies with `summonr allow list asylum-03 --json` that the active grant is exactly `file.read_text` on `root=/tmp/asylum-03/inbox`, and confirms the run returns.)*

<details>
<summary>Hint</summary>

Run: `summonr allow asylum-03 --from file --select read_text --on root=/tmp/asylum-03/inbox`. If you accidentally granted a broader scope, revoke it first with `summonr disallow asylum-03 --from file --all --under /tmp/asylum-03`. See [Authority model](../schools/abjuration/authority.md).

</details>

Next: [Trial 4: Mana](04-mana.md).
