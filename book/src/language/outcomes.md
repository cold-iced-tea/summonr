# Outcomes and exit codes

## Summon outcomes

Every **summon** (run) that starts ends in one of ten outcomes and commits an **epitaph** (signed receipt) and `summon.finished` audit-log row in the same SQLite transaction:

| Outcome | Rubric | Meaning | Exit code (`--wait`) |
| --- | --- | --- | --- |
| `returned` | AT REST | Finished with its declared return value. | 0 |
| `abstained` | KEPT SILENCE | Finished; a top-level model or child ritual step abstained. The run returns no data: `result` is `{"withheld": true}`. | 0 |
| `held` | AWAITING LEAVE | Finished with at least one write waiting for the owner's approval (a **petition**). Nothing failed and nothing held was applied. | 6 |
| `exhausted` | SPENT | Reached a **mana** ceiling (`requests`, `tokens`, `cost`, `time`, `tool_calls`, `items`). A per-call size bound such as `max_bytes` is not mana: crossing it is `failed`. | 10 |
| `cancelled` | BANISHED | Stopped by `banish` / `stop`. | 11 |
| `invalid` | SPOKE AMISS | A model reply failed to parse as JSON or violated its schema, or a `data.*` check (including `data.assert`, `- assert:`, and `- fail:`) rejected a value. | 11 |
| `failed` | FELL | Any other runtime failure (refused or errored external tool, a read over its per-call `max_bytes` bound, failed `if` expression, missing replay entry). | 11 |
| `unverified` | UNVERIFIED | A completed write failed its read-back `verify` check. | 11 |
| `interrupted` | LOST | The core stopped mid-run; completion could not be established. | 11 |
| `drifted` | DRIFTED | A `replay --strict` run finished with unused recorded entries. | 12 |

When a summon ends without returning, `result` holds `{"partial": ...}` with completed batch items, counts, and finished top-level step outputs so work is not lost. An abstention inside an `each` marks only that *item* `abstained`.

## What an abstention withholds

A step that abstains keeps its `status` and nothing else. Its output stays in the run record for the owner and is **withheld** from everything a ritual or a caller can read:

- `steps.ID.output` of an abstained step, and `outputs` of an abstained loop item, cannot be read. `steps.ID.status` can. An abstained item is named by its index, never by an `id` from its data.
- `steps.EACH.values` holds the outputs of the items that returned. `steps.EACH.counts` says how many abstained.
- An abstained run does not render `return` or apply `output_schema`. Its `result` is exactly `{"withheld": true}`. Key on the **outcome**, never on the result's shape: an ordinary ritual may return the same JSON.
- A step that would read withheld output **stops** the frame it is in (the loop item, the child ritual, or the run). It is never retried and never handed to a `fallback`. In a frame that abstained, the frame ends `abstained`; elsewhere the step fails. `on_failure: continue` on an enclosing loop still applies.
- A **condition** that reads withheld output is `unknown` instead: see [Expressions](expressions.md#unknown).
- Callers other than the owner (an agent over MCP, a familiar) get the abstaining step's events without what the model said.

## Writes after an abstention

- In a scope where a step abstained, a write is `denied`, in child rituals called from that scope too.
- Inside the `unknown:` branch of an `if` whose condition read every step that abstained in that scope, a write is **held** for the owner instead.
- Anywhere else, a write that *depends on* an abstention is **held**, under any approval floor including `never`. That covers a write that reads a loop's `counts` or `values` after an item abstained, a write in a branch chosen by such a value, and a child ritual called from one. Once a step has read such a value, every later write in the same scope is held too, because whether it runs at all depended on that step: an `assert` on a loop's `counts` followed by a write with fixed arguments is the plain case. A child ritual given such a value as an argument is held throughout. The same goes for what follows a loop in which an item abstained, unless the loop has `on_failure: continue`: a loop that stops at a failed item finished only because of how its items ended. The petition's `held_by` lists `unknown`.

## The `held` outcome

Only a root run ends `held`. A child ritual keeps its own outcome and does not fail its parent; a pact callee keeps its outcome and its delivery lists what is held. Precedence: a failure, then `drifted`, then `held`, then `abstained`, then `returned`. The outcome is fixed when the run ends; a later permit or decline does not change it.

Every run record carries `held` (the ids of the petitions still pending), `abstained` (`true` when the run abstained, also under `held`) and, when the run looped, `items: {returned, abstained, failed}`. A simulated run files no petition and stays `returned` with `would_hold`.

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
| 6 | `held`: the run ended with a write waiting for approval; `data.held` lists the petitions. Nothing failed. |
| 7 | Wait timed out (`--timeout`); the summon is still running. |
| 8 | Core unavailable or probed provider unreachable. |
| 10 | `exhausted` (mana ceiling reached). |
| 11 | `failed`, `invalid`, `cancelled`, `interrupted`, `unverified`, or durable storage failure (`storage_failed`). |
| 12 | `drifted` run outcome (`replay --strict` with unused recorded entries), assay drift (`assay`), or provider capability mismatch (`attune`). |
| 13 | Inconclusive assay or provider capability probe. |
| 14 | Drill failed (one or more cases failed). |
| 15 | Verification failed (`summonr verify` on chain, mark, or export). |

Next: [Reagents (`file`)](../reagents/file.md) · [CLI reference](../cli-mcp/cli.md).
