# 5. Mana

> *Elric knew. The sword told him, without words of any sort. Stormbringer needed to fight, for that was its reason for existence. Stormbringer needed to kill, for that was its source of energy, the lives and the souls of men, demons—even gods.*
>
> — Michael Moorcock, *Elric of Melniboné*

**Mana** is the hard per-run ceiling on what a **summon** (one run) may spend: model calls (`requests`), `tokens`, `cost`, wall `time`, `tool_calls`, and loop `items`. Summonr checks `requests: 0` at compile time and counts every model call *before* admitting it. *(For token ceilings, prompt tokens are only reported after inference, so a single request can exceed `mana.tokens`; Summonr caps generation and stops dependent work immediately if an overrun occurs—see [What is not built yet](../not-built-yet.md).)* When any ceiling is reached, the run stops with outcome `exhausted` (exit `10`) and preserves finished work in `result.partial`.

Mana prices inference and contact with the world. Pure code is free: a `data.*` step (and anything else the effect listing marks `pure`) spends no `tool_calls` and no `items`, inside loops, branches, fallbacks and child rituals alike, and no declared price or pool applies to it. An `each` iteration spends an item only when its body can do something that is not pure; the effect listing says which. Pure work is bounded by `time` and by the data limits instead (see [Trial 4: Mana](../asylum/04-mana.md)). The exhaustion message names what spent the budget, for example `mana exhausted: tool call limit reached (60); most spent by checks/on_disk (23), meta (1)`.

> **Per-run scope:** Mana caps a single run (including any child rituals and retries inside it). It does not cap an external agent's own conversation with its model provider, and a standing cross-run **mana pool** is [not built yet](../not-built-yet.md).

See [Ritual format](../language/ritual-format.md) and [Outcomes and exit codes](../language/outcomes.md) for all mana fields and `result.partial`.

## Hand this to your agent

> Read [Ritual format](../language/ritual-format.md) and [Outcomes and exit codes](../language/outcomes.md).
>
> 1. Confirm via `compile_ritual` (MCP) or `summonr compile` (offline) that a copy of `morning-brief.yaml` with `mana: {requests: 0}` and a reachable model step is refused (exit `2`).
> 2. Draft `morning-brief.yaml` to split `raw_notes`, filter blank lines, and classify each note inside an `each:` loop with `mana: {requests: 2, tokens: 4000, tool_calls: 10, items: 50, time: 60s}`. Submit via `propose_ritual` (MCP) or hand me the file to `inscribe --replace`.
> 3. Once accepted, run with three notes (`"Production DB disk at 96%\nReview PR #42 before Friday\nNightly backup failed on eu-west"`) via `run_ritual` (MCP) or CLI `--wait --json`.
> 4. Expect exit `10` (`outcome: "exhausted"`) with `partial.triaged.counts.processed == 2` and `remaining == 1`. Report the counts and the two preserved classifications back to me.

## What the ritual and commands look like

Compile-time refusal when `requests: 0` meets a reachable model step (exit `2`):

```console
$ summonr compile morning-brief-zero.yaml
summonr: definition does not satisfy its contract: step classify: reachable model step cannot run when `mana.requests` is 0; remove the model step or raise `mana.requests`
```

Batch ritual with `requests: 2`:

```yaml
language_version: 1
ritual: morning-brief
description: Classify a batch of morning-brief notes under a strict mana ceiling.
inputs:
  raw_notes: {type: string}
model: ollama/qwen3:4b
settings: {temperature: 0}
reagents:
  data: {select: [split, filter]}
mana: {requests: 2, tokens: 4000, tool_calls: 10, items: 50, time: 60s}
steps:
  - id: lines
    operation: data.split
    arguments: {text: "${inputs.raw_notes}", separator: "\n"}
  - id: items
    operation: data.filter
    arguments:
      values: "${steps.lines.output}"
      predicate: "trim(item) != ''"
  - id: triaged
    each: note in steps.items.output
    steps:
      - id: classify
        model:
          instructions: >-
            Classify the note as urgent (outage/data loss), normal (routine), or abstain (too vague).
            Return JSON with priority and a short reason.
          prompt: "${note}"
          schema:
            type: object
            additionalProperties: false
            required: [priority, reason]
            properties:
              priority: {type: string, enum: [urgent, normal, abstain]}
              reason: {type: string}
          abstain_if: output.priority == "abstain"
return:
  triaged: "${steps.triaged.output}"
```

*(Output below from Gemma 4 26B on a local OpenAI-compatible server)*:

```console
$ summonr inscribe morning-brief.yaml --replace
Inscribed morning-brief as version 3.
  hash       fa147e0254bb77d85c1bd418917e6287fbca839263ce09985c5aac0e042c2782
  lines                                  pure              data.split · deterministic
  items                                  pure              data.filter · deterministic
  triaged                                pure              each · deterministic
                                         ↳ each iteration spends one item
  triaged/classify                       read              gemma/local-worker · probabilistic
                                         ↳ output is a model's claim; its structure is checked

$ THREE=$'Production DB disk at 96%\nReview PR #42 before Friday\nNightly backup failed on eu-west'
$ summonr run morning-brief --arg raw_notes="$THREE" --wait
{
  "partial": {
    "triaged": {
      "counts": {
        "abstained": 0,
        "applied": 0,
        "failed": 0,
        "held": 0,
        "interrupted": 1,
        "invalid": 0,
        "observed": 0,
        "processed": 2,
        "remaining": 1,
        "returned": 2,
        "selected": 3,
        "simulated": 0,
        "unverified": 0
      },
      "items": [
        {
          "effects": [],
          "error": null,
          "interrupted": false,
          "item": "0",
          "outputs": {
            "classify": {
              "priority": "urgent",
              "reason": "High disk utilization on a production database poses an immediate risk of service outage or data corruption if the disk reaches 100%."
            }
          },
          "status": "returned",
          "steps": {
            "classify": "returned"
          }
        },
        {
          "effects": [],
          "error": null,
          "interrupted": false,
          "item": "1",
          "outputs": {
            "classify": {
              "priority": "normal",
              "reason": "Routine task involving a code review with a specific deadline, but no indication of system failure or data loss."
            }
          },
          "status": "returned",
          "steps": {
            "classify": "returned"
          }
        },
        {
          "effects": [],
          "error": "mana exhausted: request limit of 2 reached",
          "interrupted": true,
          "item": "2",
          "outputs": {},
          "status": "exhausted",
          "steps": {}
        }
      ]
    }
  }
}
* ELEGY SPENT (exhausted) · 00:00 · 2 requests · 209 tokens
  mana exhausted: request limit of 2 reached
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

## You do this yourself

No tool grants are issued yet, but **you** set the budget you are willing to spend per run. Before inscribing a ritual that calls a paid model, check its `mana:` line (`requests`, `tokens`, `cost`, `time`) yourself.

## Checkpoint

Verify that the 3-note run exits with code `10` (`ELEGY SPENT (exhausted)`), stopped before making a 3rd model call, and preserved the first 2 classifications in `partial.triaged.items` (`processed: 2, remaining: 1`).

Next, hold a file write for your sign-off in [Chapter 6: Petitions](06-petitions.md).
