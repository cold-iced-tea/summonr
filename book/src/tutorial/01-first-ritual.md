# 1. A ritual with no model

Start without a model and without filesystem access. Deterministic work—splitting text, stripping blank lines and `#` comments, counting items—belongs in pure code, not in a prompt. A **ritual** (a saved YAML procedure) declares its typed inputs, its pure `data` **reagent** (scoped tool family), and a hard **mana** ceiling of `requests: 0` so Summonr proves at compile time it can never call a model.

For full field syntax and built-in `data.*` operations, see [Ritual format](../language/ritual-format.md) and [The `data` standard library](../language/data.md).

## Hand this to your agent

> Read [For agents](../start/for-agents.md), [Ritual format](../language/ritual-format.md), and [The `data` standard library](../language/data.md).
>
> 1. In a temporary `SUMMONR_HOME` (`export SUMMONR_HOME="$(mktemp -d)"`), write `morning-brief.yaml` (`language_version: 1`, `ritual: morning-brief`) that takes `raw_notes: {type: string}`, declares `reagents: {data: {select: [split, filter, count]}}` and `mana: {requests: 0, tool_calls: 10, items: 500, time: 10s}`, splits on `"\n"`, filters out blank lines and `#` comments, counts the remaining items, and returns `{count, items}`.
> 2. Run `summonr compile morning-brief.yaml` (expect `valid: true`), `summonr inscribe morning-brief.yaml --json`, `summonr rehearse morning-brief --arg raw_notes="$RAW" --json`, and `summonr run morning-brief --arg raw_notes="$RAW" --wait --json` using `# Monday inbox\nDisk space at 95%\n\nReview PR #42\nOrder coffee beans`.
> 3. Fix any compile errors and report the `outcome` (`returned`, exit `0`), `count` (`3`), and `items` back to me.

## What the ritual and commands look like

```yaml
language_version: 1
ritual: morning-brief
description: Split raw notes into clean non-comment lines and count them.
inputs:
  raw_notes: {type: string}
reagents:
  data: {select: [split, filter, count]}
mana: {requests: 0, tool_calls: 10, items: 500, time: 10s}
steps:
  - id: lines
    operation: data.split
    arguments: {text: "${inputs.raw_notes}", separator: "\n"}
  - id: items
    operation: data.filter
    arguments:
      values: "${steps.lines.output}"
      predicate: "trim(item) != '' and not starts_with(trim(item), '#')"
  - id: total
    operation: data.count
    arguments: {value: "${steps.items.output}"}
return:
  count: "${steps.total.output}"
  items: "${steps.items.output}"
```

```console
$ summonr compile morning-brief.yaml
{"definition":{...},"effects":[{"determinism":"deterministic","effect":"pure","kind":"operation","notes":[],"step":"lines","what":"data.split"},{"determinism":"deterministic","effect":"pure","kind":"operation","notes":[],"step":"items","what":"data.filter"},{"determinism":"deterministic","effect":"pure","kind":"operation","notes":[],"step":"total","what":"data.count"}],"hash":"01a94bafe5c491ee34e5f8725b2883c583b057fa2f97c3e32f9d5ea2499e65fa","language_version":1,"valid":true,"warnings":[]}
# (`definition` is abbreviated with `{...}` here; the command prints the full compiled JSON.)

$ export SUMMONR_HOME="$(mktemp -d)"
$ summonr inscribe morning-brief.yaml
Inscribed morning-brief as version 1.
  hash       01a94bafe5c491ee34e5f8725b2883c583b057fa2f97c3e32f9d5ea2499e65fa
  lines                                  pure              data.split · deterministic
  items                                  pure              data.filter · deterministic
  total                                  pure              data.count · deterministic

$ RAW=$'# Monday inbox\nDisk space at 95%\n\nReview PR #42\nOrder coffee beans'
$ summonr rehearse morning-brief --arg raw_notes="$RAW"
* REHEARSAL · morning-brief version 1
  hash       01a94bafe5c491ee34e5f8725b2883c583b057fa2f97c3e32f9d5ea2499e65fa
  inputs     {"raw_notes":"# Monday inbox\nDisk space at 95%\n\nReview PR #42\nOrder coffee beans"}
  model      none of its own
  mana       {"items":500,"requests":0,"time":"10s","tool_calls":10}
* EFFECTS
  lines                                  pure              data.split · deterministic
  items                                  pure              data.filter · deterministic
  total                                  pure              data.count · deterministic
* AUTHORITY
  every required permission is granted
  No inference, tool call, or external action was performed. Model decisions and live tool results stay unresolved.

$ summonr run morning-brief --arg raw_notes="$RAW" --wait
{
  "count": 3,
  "items": [
    "Disk space at 95%",
    "Review PR #42",
    "Order coffee beans"
  ]
}
* ELEGY AT REST (returned) · 00:00 · 0 requests · 0 tokens
```

(`ELEGY` is Summonr's term for a finished run's summary record; `AT REST (returned)` means it succeeded.)

## You do this yourself

No authority decision is needed yet: `data.*` is pure and blind to files, network, clocks, and models, so `morning-brief` holds zero grants.

## Checkpoint

Verify that the rehearsal lists only `pure` effects with `requests: 0`, and that the run exits `0` (`returned`) with `count: 3`, `0 requests`, and `0 tokens`.

Next, run a ritual that reads files **before** granting it permission—and watch Summonr refuse it—in [Chapter 2: Grants](02-grants.md).

---

*Replaces `examples/01-no-model.md`.*
