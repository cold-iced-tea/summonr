# 3. Mana

**Mana** is the hard per-run ceiling on what a **summon** (one run) may spend: model calls (`requests`), `tokens`, `cost`, wall `time`, `tool_calls`, and loop `items`. *(In today's YAML and CLI syntax, mana is still spelled `essence:` until the rename lands.)* When any ceiling is reached, Summonr stops the run with outcome `exhausted` (exit code `10`) and preserves completed work in `result.partial`.

> **Per-run scope:** Mana caps a single run (including any child rituals and retries inside it). It does not cap an external agent's own conversation with its model provider, and a standing cross-run **mana pool** is [not built yet](../not-built-yet.md).

## `requests: 0` is checked at compile time

If a ritual declares `requests: 0` and contains any reachable model step—directly, inside an `if` branch, inside a loop, or inside a child ritual—`summonr compile` refuses it before anything runs:

```console
$ summonr compile morning-brief-zero.yaml
summonr: definition does not satisfy its contract: step classify: reachable model step cannot run when `essence.requests` is 0; remove the model step or raise `essence.requests`
```

Exit code is `2` (`invalid_input`).

## Hit a ceiling for real (`exhausted`, exit 10)

Combine Chapter 1's line splitter with Chapter 2's classifier in an `each` loop, and set a tight ceiling of `requests: 2`:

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
essence: {requests: 2, tokens: 4000, tool_calls: 10, items: 50, time: 60s}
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

Inscribe version 3 and run it on **three** notes so item 3 hits the 2-request ceiling *(output below from Gemma 4 26B on a local OpenAI-compatible server)*:

```console
$ summonr inscribe morning-brief.yaml --replace
Inscribed morning-brief as version 3.
  hash       fa147e0254bb77d85c1bd418917e6287fbca839263ce09985c5aac0e042c2782
  lines                                  pure              data.split · deterministic
  items                                  pure              data.filter · deterministic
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
          "error": "essence exhausted: request limit of 2 reached",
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
  essence exhausted: request limit of 2 reached
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

Check the exit code: `echo $?` prints `10`. Summonr counted the request before admitting item 2, refused the third model call, and kept the two finished classifications in `partial.triaged.items` with `processed: 2, remaining: 1`.

Next, let `morning-brief` read real files from a folder under explicit permissions in [Chapter 4: Grants](04-grants.md).

---

*Replaces parts of `concepts/essence.md` and `examples/05-batches-and-budgets.md`.*
