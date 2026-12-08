# Export a dataset from runs

Use `summonr dataset export FILE` (or `summonr exhume FILE`) to turn ended runs into local JSONL. Choose a ritual with `--ritual`, an outcome with `--outcome`, or a window with `--since YYYY-MM-DD` and `--until YYYY-MM-DD`. The window includes both dates and uses the run's end time in UTC.

The file has one record per recorded model step. A run that made no model call, because code rules decided it, has one record with `step: null` if it carries a label: a decided petition or an assay verdict. A run with neither a model step nor a label has no record. Retries at the same recorded site use the last attempt. Mock runs are included and carry `"mock": true`.

Labels include decided petitions, assay correctness with the case ID, and drift evidence when available. A petition the owner denied with `summonr petition emend` carries `correction: {step, fields, by, at}`, the answer the model should have given; a plain denial has no `correction`. If the relationship between a petition and the step cannot be established from the run, the record carries all of the run's decided petitions. A record with `step: null` carries all of them.

## Record format

Each line is one JSON object with `schema_version: 2`. Version 2 added `inputs`, `output` and records with `step: null`. Every version 1 field keeps its meaning.

| Field | Meaning |
|---|---|
| `schema_version` | `2`. |
| `run_id` | The summon's ID. |
| `ritual`, `ritual_hash`, `version` | The ritual name, definition hash and version the run used. |
| `step` | The model step's ID, or `null` for a run with no model step. |
| `site` | The recorded call site, such as `batch[1]/inside` inside an `each`. Equals `step` for older records without site identity. `null` with `step`. |
| `item_index`, `item_indices` | The zero-based `each` item index of the innermost loop, and all of them from outermost to innermost. `null` and `[]` outside a loop. |
| `model` | The model the step called, or `null`. |
| `model_fingerprint` | The served model's fingerprint, from the step or the assay baseline, `"mock"` for mock models, or `null` when unknown. Older records may lack it. |
| `mock` | `true` when the model is a `mock/` backend. `false` for a run with no model step. |
| `inputs` | The run's typed inputs as recorded when it started, or `null` if none were recorded. |
| `request` | The outgoing payload as stored (instructions, prompt and settings) and the declared `schema`, or `null` with `step`. |
| `response` | The `raw` reply and its `parsed` value. `parsed` is `null` if the reply does not parse against the declared schema. `null` with `step`. |
| `output` | The value the run returned, as recorded, or `null` if it recorded none. |
| `usage` | Token usage reported for the step, or `null`. |
| `run_outcome` | How the run ended, such as `returned` or `failed`. |
| `labels.petitions` | Decided petitions: `operation`, `status` (`applied`, `denied` or `stale`) and `decided` time in milliseconds. Always present, possibly `[]`. |
| `labels.assay` | `{case_id, correct}` when the run was an assay trial with a verdict. |
| `labels.drift` | `{run, assay}` drift evidence, present only when there is some. |

**Review the file before sharing.** Inputs, outputs, prompts and replies may include file, mail, and web contents. With `--fingerprints-only` each `inputs`, `request`, `response` and `output` value is replaced by `{"sha256": ...}`, a SHA-256 digest of its canonical JSON. A `null` stays `null`. The run and label metadata stay in the file. The owner or an admin can export. Summonr writes a private local file and requires `--replace` to overwrite one. Export any records you want to keep before running `summonr audit prune`.

```bash
summonr dataset export ./runs.jsonl --ritual classify-message --outcome returned
jq -c '{run_id, step, inputs, labels}' ./runs.jsonl
```
