# The Asylum: prove the fundamentals

> *The purpose of life is to be defeated by greater and greater things.*
>
> — Rainer Maria Rilke

This section is short and hard on purpose. Seven trials teach the seven core mechanics—one per room—by making you fix broken rituals, read refusals, and pass a concrete check before moving on.

Nothing after the Asylum re-explains these basics. Once you clear Trial 7, the [Tutorial](../tutorial/index.md) assumes you know how to compile, grant, hold, verify, and read records on your own.

Set up an isolated temporary home before starting:

```bash
export SUMMONR_HOME="$(mktemp -d)"
```

*(Reference solutions live in `examples/asylum/solutions/` for CI and agents. Reading them before passing a trial defeats the point.)*

## The seven trials

1. [Trial 1: Steps](01-steps.md) — pure `data` operations with `mana.requests: 0`
2. [Trial 2: A model step](02-model-step.md) — typed JSON schema validated on a real model
3. [Trial 3: Grants](03-grants.md) — read the exit-`4` refusal and grant the exact scope (no excess)
4. [Trial 4: Mana](04-mana.md) — fix an `exhausted` loop by doing less work, without raising `mana.requests`
5. [Trial 5: Holds](05-holds.md) — two held writes; permit one and deny the other
6. [Trial 6: Receipts](06-receipts.md) — verify an export with the core's public key, tamper with a copy, and see exit `15`
7. [Trial 7: The boss](07-boss.md) — model step, grant, mana, hold, and receipt in one ritual (fails twice before you beat it)
