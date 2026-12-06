# Koans

> *I do not deny that what happened to us is a thing worth laughing at. But it is not worth telling, for not everyone is sufficiently intelligent to be able to see things from the right point of view.*
>
> — Miguel de Cervantes, *Don Quixote*

Learn Summonr by fixing small, broken rituals—like Rustlings or Ruby Koans. Each koan lives under `examples/koans/` and teaches one idea through the compiler, a runtime refusal, or a failing **drill** (an offline check file).

Run every koan in a temporary `SUMMONR_HOME` so your own grimoire stays clean:

```bash
export SUMMONR_HOME="$(mktemp -d)"
```

## The koans

1. [01. Missing input type](01-missing-input-type.md) — static type checking at `compile` time
2. [02. Schema mismatch](02-schema-mismatch.md) — model outputs rejected as `invalid` (exit `11`)
3. [03. Mana too small](03-mana-too-small.md) — hitting a per-run `requests` ceiling (`exhausted`, exit `10`)
4. [04. Missing grant](04-missing-grant.md) — deny-by-default refusal (`not_authorized`, exit `4`), fixed by the owner's `allow`
5. [05. Use code, not a model](05-use-code-not-model.md) — `mana.requests: 0` refusing a reachable model step at compile time
