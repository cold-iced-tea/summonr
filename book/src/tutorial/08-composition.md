# 8. Composition

A saved **ritual** can be called as a step inside another ritual. When you **inscribe** the parent, Summonr pins the child ritual's version, verifies every argument against the child's declared inputs, ensures the child asks for no more authority than the parent declares, and shares the parent's **mana** (per-run budget) across every child call.

## Write a child ritual with `retry` and `fallback`

Save `classify-note.yaml` as a reusable single-note classifier. If the model call fails after 2 retries (`retry: 2`), the `fallback:` block returns a safe `abstain` instead of crashing the batch:

```yaml
language_version: 1
ritual: classify-note
description: Classify a single note with retry and a safe abstain fallback.
inputs:
  note: {type: string}
model: ollama/qwen3:4b
settings: {temperature: 0}
reagents:
  data: {select: [get]}
essence: {requests: 2, tokens: 2000, time: 60s}
steps:
  - id: classify
    retry: 2
    model:
      instructions: >-
        Classify the note as urgent (outage/data loss), normal (routine), or abstain (too vague).
        Return JSON with priority and a short reason.
      prompt: "${inputs.note}"
      schema:
        type: object
        additionalProperties: false
        required: [priority, reason]
        properties:
          priority: {type: string, enum: [urgent, normal, abstain]}
          reason: {type: string}
      abstain_if: output.priority == "abstain"
    fallback:
      - id: safe_abstain
        operation: data.get
        arguments: {value: {priority: "abstain", reason: "fallback"}, path: ""}
return:
  priority: "${steps.classify.output.priority}"
  reason: "${steps.classify.output.reason}"
```

Inscribe the child first *(pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server)*:

```console
$ summonr inscribe classify-note.yaml
Inscribed classify-note as version 1.
  hash       58172f9b17f5241689d91747b4190a645c54ca87ec4ae2e98e8a87cdeec3c2f3
  classify                               read              gemma/local-worker · probabilistic
                                         ↳ output is a model's claim; its structure is checked
  classify/fallback/safe_abstain         pure              data.get · deterministic
```

## Call the child inside `each` and branch with `if`

Now update `morning-brief.yaml` to call `classify-note` for every note in a batch, count the urgent items, and run an `if:` branch when any urgent item is found. Keep the parent's mana at `requests: 2` so you can watch it cap the child calls too:

```yaml
language_version: 1
ritual: morning-brief
description: Triage a batch of notes using the classify-note child ritual.
inputs:
  raw_notes: {type: string}
reagents:
  data: {select: [split, filter, count]}
essence: {requests: 2, tokens: 4000, tool_calls: 20, items: 50, time: 60s}
steps:
  - id: lines
    operation: data.split
    arguments: {text: "${inputs.raw_notes}", separator: "\n"}
  - id: notes
    operation: data.filter
    arguments:
      values: "${steps.lines.output}"
      predicate: "trim(item) != ''"
  - id: triaged
    each: n in steps.notes.output
    steps:
      - id: one
        ritual: classify-note
        arguments: {note: "${n}"}
  - id: urgent
    operation: data.filter
    arguments:
      values: "${steps.triaged.output}"
      predicate: "item.status == 'returned' and item.outputs.one.priority == 'urgent'"
  - id: urgent_count
    operation: data.count
    arguments: {value: "${steps.urgent.output}"}
  - if: steps.urgent_count.output > 0
    then:
      - id: flag
        operation: data.filter
        arguments: {values: ["needs attention"], predicate: "true"}
return:
  urgent_count: "${steps.urgent_count.output}"
  triaged: "${steps.triaged.output}"
```

Inscribe the parent and run it on two notes:

```console
$ summonr inscribe morning-brief.yaml --replace
Inscribed morning-brief as version 3.
  hash       089a785bdbcf37e96e5b915f6463ddb6a23cc32748e9e0adfb4408c0b099481a
  lines                                  pure              data.split · deterministic
  notes                                  pure              data.filter · deterministic
  triaged/one > classify-note v1 / classify read              gemma/local-worker · probabilistic
                                         ↳ output is a model's claim; its structure is checked
  triaged/one > classify-note v1 / classify/fallback/safe_abstain pure              data.get · deterministic
  urgent                                 pure              data.filter · deterministic
  urgent_count                           pure              data.count · deterministic
  #6/flag                                pure              data.filter · deterministic

$ TWO=$'Production DB disk at 96%\nReview PR #42 before Friday'
$ summonr run morning-brief --arg raw_notes="$TWO" --wait
{
  "triaged": [
    {
      "effects": [],
      "error": null,
      "interrupted": false,
      "item": "0",
      "outputs": {
        "one": {
          "priority": "urgent",
          "reason": "High disk utilization on a production database poses an immediate risk of service outage or data corruption if the disk reaches 100%."
        }
      },
      "status": "returned",
      "steps": { "one": "returned" }
    },
    {
      "effects": [],
      "error": null,
      "interrupted": false,
      "item": "1",
      "outputs": {
        "one": {
          "priority": "normal",
          "reason": "Routine task involving a code review with a specific deadline, but no indication of system failure or data loss."
        }
      },
      "status": "returned",
      "steps": { "one": "returned" }
    }
  ],
  "urgent_count": 1
}
* ELEGY AT REST (returned) · 00:00 · 2 requests · 209 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

## Mana is shared across children

Even though `classify-note` allows `requests: 2` on its own, every child call spends from **every ancestor's** mana meter as well. Running the same parent on **three** notes exhausts the parent's `requests: 2` limit inside the third child call (exit code `10`):

```console
$ THREE=$'Production DB disk at 96%\nReview PR #42 before Friday\nNightly backup failed on eu-west'
$ summonr run morning-brief --arg raw_notes="$THREE" --wait
...
* ELEGY SPENT (exhausted) · 00:00 · 2 requests · 209 tokens
  essence exhausted: in classify-note (s-ca5497a858e4095df97317545761307a): essence exhausted: request limit of 2 reached
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

A child ritual can never escape its parent's budget or widen its parent's grants. Next, hand `morning-brief` to a named AI agent in [Chapter 9: Familiars](09-familiars.md).

---

*Replaces `guides/composing-rituals.md` and `examples/04-only-when-needed.md`.*
