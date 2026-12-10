# Outcomes and exit codes

## Summon outcomes

Every **summon** (run) that starts ends in one of nine outcomes and commits an **epitaph** (signed receipt) and `summon.finished` audit-log row in the same SQLite transaction:

| Outcome | Rubric | Meaning | Exit code (`--wait`) |
| --- | --- | --- | --- |
| `returned` | AT REST | Finished with its declared return value. | 0 |
| `abstained` | KEPT SILENCE | Finished; a top-level model or child ritual step abstained. | 0 |
| `exhausted` | SPENT | Reached a **mana** ceiling (`requests`, `tokens`, `cost`, `time`, `tool_calls`, `items`). A per-call size bound such as `max_bytes` is not mana: crossing it is `failed`. | 10 |
| `cancelled` | BANISHED | Stopped by `banish` / `stop`. | 11 |
| `invalid` | SPOKE AMISS | A model reply failed to parse as JSON or violated its schema, or a `data.*` check (including `data.assert`, `- assert:`, and `- fail:`) rejected a value. | 11 |
| `failed` | FELL | Any other runtime failure (refused or errored external tool, a read over its per-call `max_bytes` bound, failed `if` expression, missing replay entry). | 11 |
| `unverified` | UNVERIFIED | A completed write failed its read-back `verify` check. | 11 |
| `interrupted` | LOST | The core stopped mid-run; completion could not be established. | 11 |
| `drifted` | DRIFTED | A `replay --strict` run finished with unused recorded entries. | 12 |

When a summon ends without returning, `result` holds `{"partial": ...}` with completed batch items, counts, and finished top-level step outputs so work is not lost. An abstention inside an `each` marks only that *item* `abstained`.

## Batch item states and write states

- **Batch item states:** `returned`, `abstained`, `invalid`, `failed`, `unverified`, `exhausted`.
- **Write states:**
  - `applied` — performed (evidence class: `observed by the runtime` if verified, `reported by the tool` otherwise).
  - `held` — paused as a **petition**, not performed.
  - `unverified` — performed, but read-back verification did not match.
  - `simulated` — authorized, then not performed (`--simulate`, every replay, and every drill; files no petition and carries `would_hold: true` when held).

## CLI exit codes

| Code | Meaning |
| --- | --- |
| 0 | Success (`returned`, `abstained`, or assay within tolerance). |
| 1 | Unexpected error. |
| 2 | Invalid syntax, input, ritual definition, or configuration (`invalid_syntax` / `invalid_input`). |
| 3 | Not found: ritual, summon, petition, reagent, provider, or file (including missing cassette/drill). |
| 4 | Not authorized: missing grant, `user_only` override by an agent, or agent requesting record/replay/simulate on host paths. |
| 5 | Conflict (`state_conflict`): stale petition, changed ritual under same version without `--replace`, idempotency-key mismatch, active-run ceiling (`busy`), drift policy refusal, or missing baseline. |
| 7 | Wait timed out (`--timeout`); the summon is still running. |
| 8 | Core unavailable or probed provider unreachable. |
| 10 | `exhausted` (mana ceiling reached). |
| 11 | `failed`, `invalid`, `cancelled`, `interrupted`, `unverified`, or durable storage failure (`storage_failed`). |
| 12 | `drifted` run outcome (`replay --strict` with unused recorded entries), assay drift (`assay`), or provider capability mismatch (`attune`). |
| 13 | Inconclusive assay or provider capability probe. |
| 14 | Drill failed (one or more cases failed). |
| 15 | Verification failed (`summonr verify` on chain, mark, or export). |

Next: [Reagents (`file`)](../reagents/file.md) · [CLI reference](../cli-mcp/cli.md).
