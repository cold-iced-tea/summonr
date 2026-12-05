# 8. Testing

Summonr gives you three testing tools—two that run offline without a model server, and one that scores a real model against a labeled baseline:

- **Drills:** feed scripted model answers to a ritual to unit-test branching, schemas, abstention, and effect counts offline. *(Scripted answers belong here—in tests—not as a stand-in for a real model in live runs.)*
- **Record and replay (cassettes):** capture a real run's model attempts and non-pure tool reads to JSON, then replay offline (writes are always simulated). `--strict` turns unused recorded entries into `drifted` (exit `12`).
- **Assays:** score a ritual against a labeled set on a real model, record a baseline, and detect accuracy or abstention drift (`0` = within tolerance, `12` = `drifted`, `13` = `inconclusive`).

See [Outcomes and exit codes](../language/outcomes.md) for exit codes `12` and `13`.

## Hand this to your agent

> Read [For agents](../start/for-agents.md) and [Outcomes and exit codes](../language/outcomes.md).
>
> 1. Update `morning-brief.yaml` with `extra: {type: boolean, default: false}` and an `if: inputs.extra` `follow_up` model step (no file write step), and re-inscribe (`summonr inscribe morning-brief.yaml --replace --json`).
> 2. Save `morning-brief.drill.yaml` (two cases: `urgent-alert` expecting `returned` and `vague-note-abstains` expecting `abstained`, both `model_calls: 1`) and run `summonr drill morning-brief --against morning-brief.drill.yaml --json` (expect `2 passed, 0 failed`).
> 3. Record a real run with `extra=true` (`--record brief.cassette.json --wait --json`), then replay offline with `extra=false --replay brief.cassette.json --strict --wait --json` (expect exit `12`, `outcome: "drifted"`).
> 4. Save `morning-brief.assay.yaml` (3 labeled cases: urgent, normal, abstain; `tolerances: {accuracy_drop: 0.05}`). **Stop and ask me to run `summonr assay morning-brief --against morning-brief.assay.yaml --baseline` myself.**
> 5. After I record the baseline, run `summonr assay morning-brief --against morning-brief.assay.yaml --json` and report the verdict and accuracy.

## What the files, commands, and outputs look like

### 1. Update `morning-brief.yaml` first, then run the offline drill

Inscribe this version of `morning-brief.yaml` before running the drill (Chapter 6's version returns `steps.save.output.petition`, which does not exist when writes are simulated in a drill):

```yaml
language_version: 1
ritual: morning-brief
description: Classify a note with an optional second check.
inputs:
  note: {type: string}
  extra: {type: boolean, default: false}
model: ollama/qwen3:4b
settings: {temperature: 0}
mana: {requests: 2, tokens: 4000, time: 60s}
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

Save `morning-brief.drill.yaml` and run the drill:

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

```console
$ summonr inscribe morning-brief.yaml --replace
$ summonr drill morning-brief --against morning-brief.drill.yaml
✓ urgent-alert
✓ vague-note-abstains
2 passed, 0 failed
```

### 2. Record a real run and replay with `--strict`

*(Pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server)*:

```console
$ summonr run morning-brief --arg note="Production DB disk at 96%" --arg extra=true --record brief.cassette.json --wait
{
  "priority": "urgent"
}
* ELEGY AT REST (returned) · 00:00 · 2 requests · 187 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)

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

### 3. Assay set (`morning-brief.assay.yaml`)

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

## You do this yourself

**Recording a baseline is an explicit owner act.** Never let an agent silently re-baseline drift away (even if it has a same-user shell; see [Isolating your agent](../start/agent-isolation.md)). Inspect the cases and record the baseline yourself, then check against it:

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

*(With only 3 cases, the Wilson 95% confidence interval is wide—`44–100%`—which is why production baselines use 20+ cases. Notice also that `backend fingerprint changed` is informational: the verdict stays `within tolerance` as long as accuracy and abstention stay inside `tolerances`.)*

## Checkpoint

Verify that the drill passes `2/2`, the strict replay exits `12` (`ELEGY DRIFTED`), and the assay reports `within tolerance` against the baseline you recorded.

Next, split `morning-brief` into composable child rituals in [Chapter 9: Composition](09-composition.md).

---

*Replaces `examples/07-assays.md` and the introductory walkthrough in `guides/safe-building.md`.*
