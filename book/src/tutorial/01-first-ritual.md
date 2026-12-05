# 1. A ritual with no model

Start without a model and without filesystem access. In this chapter you write `morning-brief` as a pure deterministic **ritual** (a saved YAML procedure): it takes a block of raw notes, splits it into lines, strips blank lines and `#` comments, and returns the cleaned list and count.

## Write `morning-brief.yaml`

Save this file as `morning-brief.yaml`:

```yaml
language_version: 1
ritual: morning-brief
description: Split raw notes into clean non-comment lines and count them.
inputs:
  raw_notes: {type: string}
reagents:
  data: {select: [split, filter, count]}
essence: {requests: 0, tool_calls: 10, items: 500, time: 10s}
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

Each top-level field has one job:

- **`inputs`**: typed parameters the caller must supply (`raw_notes: string`).
- **`reagents`**: declares which **reagent** (scoped tool family) and which specific tools (`select`) steps may call. `data` is Summonr's built-in pure standard library: it cannot touch files, clocks, network, or models, and needs no grant.
- **`essence`** (**mana**, the hard per-run ceiling—still spelled `essence` in today's YAML until the rename lands): `requests: 0` guarantees this ritual can never call a model.
- **`steps`**: run in order. Each step has an `id` and calls an `operation` (`reagent.tool`). A string that is a single `${ref}` passes the typed value (so `${steps.lines.output}` passes a list, not a string).
- **`return`**: the structured JSON output of the ritual.

## Compile offline

`summonr compile` checks syntax, types, step references, and mana rules without starting the **core** (Summonr's background daemon):

```console
$ summonr compile morning-brief.yaml
{"definition":{...},"effects":[{"determinism":"deterministic","effect":"pure","kind":"operation","notes":[],"step":"lines","what":"data.split"},{"determinism":"deterministic","effect":"pure","kind":"operation","notes":[],"step":"items","what":"data.filter"},{"determinism":"deterministic","effect":"pure","kind":"operation","notes":[],"step":"total","what":"data.count"}],"hash":"01a94bafe5c491ee34e5f8725b2883c583b057fa2f97c3e32f9d5ea2499e65fa","language_version":1,"valid":true,"warnings":[]}
```

## Inscribe, rehearse, and run

Point `SUMMONR_HOME` at a temporary directory, then **inscribe** (validate and save) the ritual into your **grimoire** (local ritual store):

```console
$ export SUMMONR_HOME="$(mktemp -d)"
$ summonr inscribe morning-brief.yaml
Inscribed morning-brief as version 1.
  hash       01a94bafe5c491ee34e5f8725b2883c583b057fa2f97c3e32f9d5ea2499e65fa
  lines                                  pure              data.split · deterministic
  items                                  pure              data.filter · deterministic
  total                                  pure              data.count · deterministic
```

Before running, **rehearse** (dry run) it with sample inputs to inspect the resolved inputs, mana ceiling, effects, and whether any permissions are missing:

```console
$ RAW=$'# Monday inbox\nDisk space at 95%\n\nReview PR #42\nOrder coffee beans'
$ summonr rehearse morning-brief --arg raw_notes="$RAW"
* REHEARSAL · morning-brief version 1
  hash       01a94bafe5c491ee34e5f8725b2883c583b057fa2f97c3e32f9d5ea2499e65fa
  inputs     {"raw_notes":"# Monday inbox\nDisk space at 95%\n\nReview PR #42\nOrder coffee beans"}
  model      none of its own
  essence    {"items":500,"requests":0,"time":"10s","tool_calls":10}
* EFFECTS
  lines                                  pure              data.split · deterministic
  items                                  pure              data.filter · deterministic
  total                                  pure              data.count · deterministic
* AUTHORITY
  every required permission is granted
  No inference, tool call, or external action was performed. Model decisions and live tool results stay unresolved.
```

Now run it and wait for the result:

```console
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

Zero model calls, zero tokens, exit code `0` (`returned`). Next, add one bounded model judgment in [Chapter 2: Asking a model](02-asking-a-model.md).

---

*Replaces `examples/01-no-model.md`.*
