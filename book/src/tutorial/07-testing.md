# 7. Testing

Summonr gives you three testing tools—two that run offline without a model server, and one that scores a real model against a labeled baseline:

- **Drills:** feed scripted model answers to a ritual to unit-test branching, schemas, abstention, and effect counts offline.
- **Record and replay (cassettes):** capture a real run's model attempts (both successes and failures) and non-pure tool reads to a JSON file, then replay offline—with writes always simulated.
- **Assays:** score a ritual against a labeled set of cases on a real model, record a baseline, and detect accuracy or abstention drift when a model or provider changes.

## Unit-test branching offline with a drill

A **drill** feeds scripted model answers to your ritual without contacting any model server and checks expected outcomes and request counts. Save `morning-brief.drill.yaml`:

```yaml
drill: morning-brief-cases
ritual: morning-brief
cases:
  - id: urgent-alert
    inputs: {note: "Disk space at 95% on build host"}
    model:
      classify: [{priority: urgent, reason: "disk nearly full"}]
    expect:
      outcome: returned
      result: {priority: urgent}
      model_calls: 1
  - id: vague-note-abstains
    inputs: {note: "Remember the thing from Tuesday"}
    model:
      classify: [{priority: abstain, reason: "not enough context"}]
    expect:
      outcome: abstained
      model_calls: 1
```

Run it:

```console
$ summonr drill morning-brief --against morning-brief.drill.yaml
✓ urgent-alert
✓ vague-note-abstains
2 passed, 0 failed
```

## Record a cassette and replay with `--strict`

Add an optional `extra` branch to `morning-brief.yaml` so you can see how replay handles unused recorded entries:

```yaml
language_version: 1
ritual: morning-brief
description: Classify a note with an optional second check.
inputs:
  note: {type: string}
  extra: {type: boolean, default: false}
model: ollama/qwen3:4b
settings: {temperature: 0}
essence: {requests: 2, tokens: 4000, time: 60s}
steps:
  - id: classify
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
  - if: inputs.extra
    then:
      - id: follow_up
        model:
          instructions: Suggest one short next action as reason, and confirm priority.
          prompt: "${inputs.note}"
          schema:
            type: object
            additionalProperties: false
            required: [priority, reason]
            properties:
              priority: {type: string, enum: [urgent, normal, abstain]}
              reason: {type: string}
return:
  priority: "${steps.classify.output.priority}"
```

Inscribe it and record a live run with `extra=true` (2 real model calls; *pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server*):

```console
$ summonr inscribe morning-brief.yaml --replace
$ summonr run morning-brief --arg note="Production DB disk at 96%" --arg extra=true --record brief.cassette.json --wait
{
  "priority": "urgent"
}
* ELEGY AT REST (returned) · 00:00 · 2 requests · 187 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

Now replay the same cassette offline with `extra=false` (a shorter path that never calls `follow_up`). Plain `--replay` warns about unused recorded entries and still returns `0`. Pass `--strict` (word form `strict`) to turn unused recorded entries into a `drifted` outcome (exit code `12`):

```console
$ summonr run morning-brief --arg note="Production DB disk at 96%" --arg extra=false --replay brief.cassette.json --strict --wait
  warning drift not checked during replay
  warning replay did not use 1 recorded entry: follow_up (1)
{
  "priority": "urgent"
}
* ELEGY DRIFTED (drifted) · 00:00 · 1 requests · 108 tokens
  replay did not use 1 recorded entry: follow_up (1)
  release    gemma/local-worker: not applicable (replay)
```

## Measure quality and drift with an assay

Save an **assay set** (a labeled YAML test file) as `morning-brief.assay.yaml`:

```yaml
assay_set: morning-brief-quality
min_cases: 3
tolerances: {accuracy_drop: 0.05}
cases:
  - id: c1
    inputs: {note: "Production database root partition is at 96% and backups failed."}
    expect: {priority: urgent}
  - id: c2
    inputs: {note: "Please review PR #42 before Friday's release."}
    expect: {priority: normal}
  - id: c3
    inputs: {note: "Remember the thing from Tuesday?"}
    expect: {priority: abstain}
```

Record a baseline on your real model, then check against it:

```console
$ summonr assay morning-brief --against morning-brief.assay.yaml --baseline
* ACCOUNT · morning-brief version 1 against morning-brief-quality
  model      gemma/local-worker
  cases      3 · 3 correct · 0 wrong · 0 invalid · 0 failed · 1 abstentions
  accuracy   100.0%  (95% interval 44–100%)
  abstained  33.3%
  cost       268 ms mean per case · 306 tokens
  Baseline recorded for this version.

$ summonr assay morning-brief --against morning-brief.assay.yaml
* ACCOUNT · morning-brief version 1 against morning-brief-quality
  model      gemma/local-worker
  cases      3 · 3 correct · 0 wrong · 0 invalid · 0 failed · 1 abstentions
  accuracy   100.0%  (95% interval 44–100%)
  abstained  33.3%
  cost       260 ms mean per case · 311 tokens
* DRIFT
  verdict    within tolerance
  change     accuracy -0.0 points · abstention +0.0 points
  backend    fingerprint changed since the baseline
  Nothing was repaired, switched, or re-baselined. Recording a new baseline is an explicit act.
```

An assay exits `0` when `within tolerance`, `12` when accuracy drops or abstention rises past `tolerances` (`drifted`), and `13` when `inconclusive` (for example, if the assay set itself changed after the baseline was recorded).

Next, split `morning-brief` into composable child rituals in [Chapter 8: Composition](08-composition.md).

---

*Replaces `examples/07-assays.md` and the introductory walkthrough in `guides/safe-building.md`.*
