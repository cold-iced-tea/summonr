# Assays and drift

Models, quantizations, and servers change underneath a ritual. An **assay** (`summonr assay`, plain spelling `summonr test`) runs a saved **ritual** against a labeled YAML **assay set** on a real model, records a **baseline**, and later detects accuracy or abstention **drift**.

## Assay sets

```yaml
assay_set: morning-brief-quality
min_cases: 20
tolerances: {accuracy_drop: 0.05, abstention_rise: 0.10}
cases:
  - id: c1
    inputs: {note: "Production database root partition is at 96% and backups failed."}
    expect: {priority: urgent}
  - id: c2
    inputs: {note: "Remember the thing from Tuesday?"}
    expect: {outcome: abstained}
```

| Field | Default | Meaning |
| --- | --- | --- |
| `assay_set` | required | Set name |
| `min_cases` | `20` | Fewer cases than this makes drift comparisons `inconclusive` (exit `13`) |
| `tolerances.accuracy_drop` | `0.05` | Maximum allowed drop in accuracy before `drifted` (exit `12`) |
| `tolerances.abstention_rise` | `0.10` | Maximum allowed rise in abstention rate before `drifted` |
| `cases[].inputs` | required | Typed inputs for the ritual |
| `touchstone` | none | Optional saved pure ritual (`mana.requests: 0`, pure `data` only, matching input schema) that computes each case's `expect` |
| `cases[].expect` | required without `touchstone` | Dotted paths into the returned object, or `outcome` for how the run should end; empty `expect` is refused |

A case is correct when the run ends `returned` or `abstained` and every `expect` path matches. An abstained run returns no data (its result is `{"withheld": true}`), so a case that should abstain is written `expect: {outcome: abstained}`; any other path fails against an abstained run. Writes are **simulated** by default so an assay measures without side effects; pass `--live` (`live`) to perform writes. Comparing a simulated run against a live baseline (or vice versa) is `inconclusive`.

## Touchstones (computed expectations)

When part of the expected answer follows a deterministic rule, name a **touchstone** ritual in the assay set instead of hand-writing `expect`:

- A touchstone must declare `mana: {requests: 0}`, use only pure `data` operations (children included), and take the exact same inputs and types as the ritual under test.
- It is pinned by content hash in the baseline; changing the touchstone makes comparisons `inconclusive`.
- If the touchstone fails on a case, that case counts under `touchstone_errors` (never as a wrong answer by the ritual), and a baseline cannot be recorded while any touchstone error exists.

## Baselines, drift verdicts, and invocation policies

```bash
# Owner records an explicit baseline for the current ritual version
summonr assay morning-brief --against morning-brief.assay.yaml --baseline

# Later: re-run the baseline's stored set and check drift
summonr assay morning-brief
```

The baseline stores the account (accuracy with a Wilson 95% interval, abstention rate, cost), the assay set and hash, mode (`simulated` or `live`), and a **fingerprint** of every model the ritual or its children can call. Baselines belong to one ritual version—inscribing a new version starts without a baseline, and recording a new baseline is always an explicit owner act.

| Verdict | When | Exit code |
| --- | --- | --- |
| `within tolerance` | Accuracy and abstention stay within `tolerances` | `0` |
| `drifted` | Accuracy fell or abstention rose past `tolerances` | `12` |
| `inconclusive` | Set, mode, or touchstone changed; fewer than `min_cases`; touchstone errors; or incomplete baseline fingerprints | `13` |

At normal invocation time, if the backend fingerprint differs from the recorded baseline, the ritual's `drift.on_mismatch` setting applies: `warn` (default), `note` (silent), or `refuse` (exit `5` until a new assay clears it).

Next: [Experiments and gleaning](experiments.md) · Back to [Alchemy, the craft of testing and refining](index.md).
