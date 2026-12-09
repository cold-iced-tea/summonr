# Drills

A **drill** (`summonr drill`, plain spelling `summonr cases`) runs a saved **ritual** against scripted model answers—no model server is contacted and every write step is **simulated**, while read operations run live under the ritual's grants unless a case names a cassette (or you run a sealed [draft drill](#drafts)). Use drills to unit-test branching (`if`), loops (`each`), JSON schema validation, `abstain_if`, retries, fallbacks, and effect counts.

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

## What a drill touches

A drill of a saved ritual never calls a model: each model step is answered by the case's script, or fails. Writes are authorized and then simulated; exec operations are refused. Reads are not simulated: unless a case names a cassette, `file`, `mail`, `cmd read`, `git`, `http` and other read operations run live under the ritual's grants. A `touchstone` runs live as a pure deterministic ritual (`mana.requests: 0`, pure `data` operations only—no model calls).

## Drafts

An agent drafting a ritual can drill it before proposing it: the MCP tool `drill_ritual` takes `definition` (the draft as a YAML or JSON string, at most 128 KiB, as for `propose_ritual`) in place of `ritual`. The drill file's `ritual:` names the draft. Nothing is saved, and the cases run as version `0`.

A draft drill is sealed, whoever asks for it:

- Model steps are answered only by the cases' scripts. No backend is contacted.
- Built-in `data` operations run. Every other operation is refused before it reaches a reagent: reads, writes, commands, network, and configured MCP or WASM reagents. A refused operation fails its step, so expect `outcome: failed` or script around it.
- A draft holds no grants, even when its text hashes the same as a granted saved ritual. It files no petitions, takes no fences and is charged no prices.
- `touchstone`, `cassette` and `sandbox` are refused, and so are host `bindings`.
- At most 32 cases. Each case's mana is capped at 64 requests, 1,000 tool calls, 10,000 items and 30 seconds, whatever the draft declares.
- A familiar's draft may call only the rituals it is allowed, and its cases run as that familiar.

The core method is `drill_draft`, on `agent.sock` and the signed socket as well as the owner's.

Next: [Assays and drift](assays.md) · Back to [Alchemy, the craft of testing and refining](index.md).
