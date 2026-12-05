# Export a dataset from runs

Use `summonr dataset export FILE` (or `summonr exhume FILE`) to turn ended runs into local JSONL. Choose a ritual with `--ritual`, an outcome with `--outcome`, or a window with `--since YYYY-MM-DD` and `--until YYYY-MM-DD`. The window includes both dates and uses the run's end time in UTC.

Each record names the run, ritual hash and version, model, and step. An `each` step includes its recorded zero-based item indices. The record carries the outgoing payload as stored, including the instructions, prompt, and settings, along with the declared schema, raw and parsed response, usage, and run outcome. Retries at the same recorded site use the last attempt. Older records may lack site identity or a model fingerprint. Mock runs are included and carry `"mock": true`.

Labels include decided petitions, assay correctness with the case ID, and drift evidence when available. If the relationship between a petition and the step cannot be established from the run, the record carries all of the run's decided petitions.

**Review the file before sharing.** Prompts and replies may include file, mail, and web contents. With `--fingerprints-only` each request and response is replaced by a SHA-256 digest of its canonical JSON. The run and label metadata stay in the file. The owner or an admin can export. Summonr writes a private local file and requires `--replace` to overwrite one. Export any records you want to keep before running `summonr audit prune`.

```bash
summonr dataset export ./runs.jsonl --ritual classify-message --outcome returned
jq -c '{run_id, step, model, labels}' ./runs.jsonl
```
