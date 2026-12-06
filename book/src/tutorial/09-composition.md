# 9. Composition

> *Education is experience, and the essence of experience is self-reliance.*
>
> — T.H. White, *The Once and Future King*

A saved **ritual** can be called as a step inside another ritual. When you **inscribe** the parent, Summonr pins the child's version, type-checks arguments against the child's inputs, verifies the child asks for no more authority than the parent declares, and shares **every ancestor's mana meter** across every child call—including `retry` and `fallback` blocks. A child ritual can never escape its parent's budget or widen its grants. *(Here `fallback:` uses a pure `data.get` step; a `fallback:` block can also call a model step on another provider, in which case the prompt is sent to that fallback provider.)*

See [Ritual format](../language/ritual-format.md) for `ritual:`, `each:`, `if:`, `retry:`, and `fallback:`.

## Hand this to your agent

> Read [For agents](../start/for-agents.md) and [Ritual format](../language/ritual-format.md).
>
> 1. Draft `classify-note.yaml` (`model: ollama/qwen3:4b`, `settings: {temperature: 0}`, `mana: {requests: 2, tokens: 2000, time: 60s}`) with `retry: 2` on `classify` and a `fallback:` using `data.get` returning `{priority: "abstain", reason: "fallback"}`. Validate (`compile_ritual` / `summonr compile`) and submit via `propose_ritual` (MCP) or hand me the file to `inscribe`.
> 2. Once `classify-note` is inscribed, draft `morning-brief.yaml` (`mana: {requests: 2, tokens: 4000, tool_calls: 20, items: 50, time: 60s}`) calling `ritual: classify-note` inside `each:` and submit via `propose_ritual` or hand me the file to `inscribe --replace`.
> 3. Once accepted, run two tests via `run_ritual` (MCP) or ask me to run them:
>    - Two notes (`"Production DB disk at 96%\nReview PR #42 before Friday"`) → expect `returned` (`urgent_count: 1`, `2 requests`).
>    - Three notes (adding `"Nightly backup failed on eu-west"`) → expect `exhausted` (exit `10`, stopped inside `classify-note` at request limit `2`).
> 4. Report both outcomes back to me.

## What the rituals and commands look like

Child ritual (`classify-note.yaml`):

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
mana: {requests: 2, tokens: 2000, time: 60s}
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

Parent ritual (`morning-brief.yaml`):

```yaml
language_version: 1
ritual: morning-brief
description: Triage a batch of notes using the classify-note child ritual.
inputs:
  raw_notes: {type: string}
reagents:
  data: {select: [split, filter, count]}
mana: {requests: 2, tokens: 4000, tool_calls: 20, items: 50, time: 60s}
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

*(Pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server)*:

```console
$ summonr inscribe classify-note.yaml
Inscribed classify-note as version 1.
  hash       58172f9b17f5241689d91747b4190a645c54ca87ec4ae2e98e8a87cdeec3c2f3
  classify                               read              gemma/local-worker · probabilistic
                                         ↳ output is a model's claim; its structure is checked
  classify/fallback/safe_abstain         pure              data.get · deterministic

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

$ THREE=$'Production DB disk at 96%\nReview PR #42 before Friday\nNightly backup failed on eu-west'
$ summonr run morning-brief --arg raw_notes="$THREE" --wait
...
* ELEGY SPENT (exhausted) · 00:00 · 2 requests · 209 tokens
  mana exhausted: in classify-note (s-9f37c21dfc53e86f6118dcfc6174ceab): mana exhausted: request limit of 2 reached
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

## You do this yourself

No grants are needed for these pure + model rituals, but **you** should read the parent's expanded effect tree (`triaged/one > classify-note v1 / …`) whenever a ritual composes children so you know every downstream effect before issuing any grants.

## Checkpoint

Verify that the 2-note run returns `urgent_count: 1` (`2 requests`) and the 3-note run exits `10` (`ELEGY SPENT (exhausted)`) inside `classify-note` when the parent's `requests: 2` ceiling is hit.

Next, pull everything together into your named familiar over MCP in [Chapter 10: Your first familiar](10-your-first-familiar.md).
