# Penance: declared compensation for writes

Status: proposal, 2026-12-04. Plain spelling: `undo`.

## Why

A ritual's writes are committed one at a time to systems Summonr does not own (a
mailbox, a git remote, an HTTP service). When a later step fails there is no
rollback. Today the record shows exactly what landed, and `finally:` lets an
author undo things by hand by testing `steps.ID.status`, but:

1. `finally` always runs; undo-only-on-failure is hand-written condition logic.
2. Inside `each`, `finally` cannot tidily reverse only the items that wrote.
3. Nothing states, before a run, which writes can be taken back and which cannot.
4. A run that was revivable (exhausted, cancelled, interrupted) must not be
   undone automatically, or `revive` would skip steps whose effects were reversed.

This is the saga pattern's compensating action, made explicit and checked, in
Summonr's terms: nothing inferred, authority outside the model, everything in
the record.

## Goals

- A write step can declare its **penance**: the steps that reverse it.
- A write step can declare that it has none (`penance: none`, with a reason).
- On a failed run, penance runs for each **applied** effect, latest first.
- `describe` / `preview` show every write's reversibility before the run.
- The record, graveyard and epitaph show what was atoned and what was not.

## Non-goals (this phase)

- Rites and pacts undoing earlier stages or calls (phase 2; see end).
- Built-in inverses chosen by the runtime. Every penance is written by the
  author. (A later opt-in `penance: inverse` for operations with a natural
  inverse, such as `mail.move` and `git.worktree_add`, is possible.)
- Any claim of atomicity or rollback. Penance is a business-level undo and can
  itself fail; the docs must say so.

## Anti-goals

- Silently undoing anything that might still be revived.
- Retrying an effect whose outcome is unknown (`unverified`, fenced `dispatched`).
- Penance that hides why a run failed: the original outcome and error stay.

## The language

```yaml
steps:
  - id: file
    operation: mail.move
    arguments: {message: "${inputs.id}", folder: Receipts}
    penance:
      - {id: unfile, operation: mail.move,
         arguments: {message: "${deed.arguments.message}", folder: "${deed.output.from}"}}
  - id: notify
    operation: http.post
    arguments: {...}
    penance: none
    because: "the webhook cannot be recalled"
```

- `penance:` is allowed only on a step whose operation is a `write` or
  `idempotent write`, or on a child-ritual step (see Children). A list of steps,
  validated, typed and granted like `finally` steps: their writes need
  `requires` and grants and appear in `describe`/`preview`.
- Inside penance, `deed` refers to the effect being atoned:
  `deed.arguments` (rendered arguments as dispatched), `deed.output`,
  `deed.evidence`, and `deed.item` (the item value when inside `each`).
  Penance also sees `inputs` and every main step, like `finally`.
- `penance: none` requires `because:` (a string). Plain spellings: `undo:` /
  `undo: none`.
- A write with neither is **undeclared**. Undeclared stays legal in language
  version 1 (no existing ritual breaks) but `lint` warns, and `describe` shows
  `reversible`, `irreversible: <because>` or `undeclared` per write.
- Lint also warns when an irreversible write is followed by any step that can
  fail and that has a later reversible write, suggesting it be moved last (the
  saga "pivot" rule: do the step you cannot take back after everything that can
  still fail).

## When penance runs

| Run outcome | Penance |
| --- | --- |
| `returned` | never |
| `abstained` | never: the model declined on purpose; earlier writes were deliberate |
| `failed`, `invalid` | automatically, before `finally` |
| `exhausted`, `cancelled`, `interrupted` | not automatically: pending. The owner chooses `summonr revive RUN` or `summonr atone RUN` (plain `undo RUN`). Reviving discards the pending penance; atoning makes the run unrevivable |

Inside `each`, an item that fails runs the penance for that item's own applied
effects, latest first, whether `on_failure` is `stop` or `continue`. An item
that returned is undone only if the whole run then needs penance.

## What gets undone

- Only `applied` effects with a declared penance, in reverse order of
  application (across top-level steps and `each` items, by ledger order).
- `held` petitions still pending are withdrawn (denied with reason
  `penance`), so an approval cannot apply a write after its run was undone.
- `unverified` effects and fences left `dispatched` are not undone: their
  outcome is unknown. They are listed as `unatoned` with reason `unknown`.
- `simulated` effects get simulated penance, so dry runs and drills preview it.
- Irreversible and undeclared applied effects are listed as `unatoned` with
  reason `irreversible` or `undeclared`.

## Limits, fences, failure

- Penance runs in the cleanup window, before `finally`, sharing
  `essence.cleanup_time` and the cleanup's fresh `tool_calls`/`items`
  allowance; model requests/tokens/cost come from what the main steps left.
  It has its own cancel flag, like `finally`.
- Penance writes are fenced. The fence key derives from the original effect's
  fence key, so `atone` run twice, or after a crash, never applies one penance
  twice.
- A penance step may carry `retry` and `fallback` like any step. If it still
  fails, the remaining penances still run (one failed undo does not stop the
  others), and that effect is `unatoned` with reason `failed` and the error.
- The run's outcome and error are never changed by penance.

## The record

- New `penance` section beside `cleanup`:
  `{outcome: atoned|partial|none|pending, atoned: [...], unatoned: [{step, item, operation, reason, error}], ms}`.
- Events `penance`, `penance.step`, `penance.end`; graveyard prints a `penance`
  row; the epitaph body covers the penance section; the MCP/JSON envelope
  carries `penance.outcome` so a calling agent knows whether the world was put
  back.

## Children

A child-ritual step may carry `penance:`. If the child failed, its own
penances ran inside it. If the child returned and the parent later fails, the
parent first runs the child's declared per-effect penances (latest first), then
the step's own `penance:` if any. This needs the child's applied effects and
their penance definitions to be reachable from the parent record. If it proves
heavy, children can ship in a follow-up and stay `undeclared` meanwhile.

## Phase 2 (not designed here)

- Rites: a stage may declare penance; a rejected gate or falsified assumption
  can atone downstream completed stages (newest first) instead of only reopening them.
- Pacts: a callee's delivery reports `penance.outcome`; a caller may request
  atonement of a delivered call as a signed pact message.
- `penance: inverse` for operations with a natural inverse.

## Approaches considered

1. **Per-step `penance:` (chosen).** Compensation lives next to the write it
   reverses, gets `deed` for free, and makes reversibility checkable per write.
2. **Ritual-level `on_failure:` block** (a `finally` that runs only on failure).
   Cheap, but leaves the hard parts to the author: which items wrote, ordering,
   double-undo after a crash, and the revive conflict.
3. **Runtime built-in inverses only.** No authoring, but breaks "nothing is
   inferred", covers only a few operations, and cannot express business undo
   (refund, close PR with a comment).

## Left to the builder

- Where `deed` is bound in `src/ritual/template.rs` / the scope, and its static
  type (output type of the deed's operation).
- How ledger order is reconstructed for reversal (effects already carry step
  and item; an event sequence number is likely enough).
- `atone` CLI/MCP spelling details, help spec, grammar test pair.
- Schema generator, SDK builder (`penance=`, `undo_none(because=)`), book pages
  (`concepts/penance.md`, ritual-format, reliability, outcomes), CHANGELOG.
