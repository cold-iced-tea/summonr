# Drills

A **drill** (`summonr drill`, plain spelling `summonr cases`) runs a saved **ritual** against scripted model answers offline—no model server is contacted and every write step is **simulated**. Use drills to unit-test branching (`if`), loops (`each`), JSON schema validation, `abstain_if`, retries, fallbacks, and effect counts.

> **Testing only:** Scripted answers and `mock/keyword` belong in drills and automated test suites—never as a stand-in for a real model when demonstrating or running live workflows.

## Drill file format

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

Each case specifies:
- `id`: unique case label.
- `inputs`: typed ritual inputs (can be overridden for all cases with `--arg k=v` / `given k=v`).
- `model`: map of step ID to a list of scripted JSON replies consumed in order (supply multiple entries to test `retry` or `each` loops).
- `expect`: assertions on `outcome`, partial `result` fields, `model_calls`, and simulated effect counts.

## Run a drill

```bash
summonr drill morning-brief --against morning-brief.drill.yaml
summonr cases morning-brief --against morning-brief.drill.yaml --json
```

Exits `0` when every case passes, `14` when one or more cases fail, `2` on invalid drill/ritual syntax, or `3` when the drill file or ritual is not found.

Next: [Assays and drift](assays.md) · Back to [Alchemy, the craft of testing and refining](index.md).

---

*Replaces the drill walkthrough in `guides/safe-building.md`.*
