# Shared jobs

A **shared job** (`summonr job`, plain spelling `summonr queue`) is a durable collection of uniquely identified items processed by multiple worker commands against one pinned ritual. The **core** (daemon) assigns disjoint batches atomically in SQLite transactions and accepts results only from the current, unexpired lease holder.

> **Compute-only boundary:** Shared jobs are for computing results (classifications, extractions, totals). Workers may read and call bounded models, but **cannot perform external writes or create held-write petitions** (including through child rituals). A database lease cannot fence a filesystem or external service.

## Create a manifest and run workers

A job manifest is JSON (up to 8 MiB and 10,000 items). The named ritual must already be inscribed; omitting `version` pins the latest version and content hash **once at job creation**:

```json
{
  "job": "receipt-totals",
  "ritual": "total-receipt",
  "version": 1,
  "items": [
    {"id": "receipt-001", "version": "snapshot-1", "args": {"text": "{\"amounts_minor\":[100,25]}"}}
  ]
}
```

The pinned ritual must declare `mana.requests` and `mana.time` (plus `mana.tokens` whenever `requests > 0`). Each item runs with its own ritual mana budget.

```bash
summonr job create receipts.json --json
summonr job work receipt-totals --arg count=2 --arg lease=1m --json   # run in one or more terminals
summonr job status receipt-totals --json                              # up to 100 items; paginate with --arg offset=N
summonr job item receipt-totals receipt-001 --json                    # up to latest 100 attempts with summon IDs
```

- `count`: `1..100` (default `1`). Each `job work` command claims a finite batch and processes its items sequentially; multiple `job work` processes run concurrently. Closing the client does not cancel an accepted batch.
- `lease`: `1s..1h` (default `5m`), covering the **whole claimed batch** with no automatic renewal.

## Ownership, recovery, and retries

Every claim records a worker ID, generation number, input version, and expiry. Summonr verifies ownership during execution and again in the commit transaction—late results from expired or superseded leases are rejected (and kept in attempt history).

- **Reclamation and restart:** A later `job work` reclaims expired claims. On core restart, in-flight claimed attempts become `interrupted` and their items return to `ready`; completed items stay `done`.
- **Exclusive acceptance, not exactly-once inference:** An in-flight model call can still finish after its lease expires, or repeat if the core crashes before committing the job row. `job status` sums root-summon requests and reported tokens across all attempts (including failed and superseded ones).
- **Explicit retries:** Only `returned` outcomes become `done`. `abstained`, `failed`, `invalid`, `cancelled`, and `exhausted` become `failed` (preserving partial results) and require an explicit retry:
  ```bash
  summonr job retry receipt-totals receipt-001 --json
  summonr job work receipt-totals --arg count=1 --json
  ```

Job commands are available over CLI and local RPC; MCP tools for shared jobs are not exposed yet.

Next: [Rites](rites.md) · Back to [Evocation, the art of calling forth](index.md).

---

*Replaces `guides/shared-jobs.md`.*
