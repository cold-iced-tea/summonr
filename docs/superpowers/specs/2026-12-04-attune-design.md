# Attune: declared provider capabilities, verified against the live engine

Status: design, awaiting owner approval. Date: 2026-12-04.

## Why

Summonr treats every provider of one `kind` as if it behaved like the engine it was first built against. On 2026-12-04 that cost two lab runs:

- **Loom** (`hrx-loom 0.2.0`, an OpenAI-compatible engine) ignores `response_format: json_schema`. Summonr sent the schema and assumed it was enforced; Qwen3-4B invented its own keys and all 150 TAT-QA cases failed validation (0.0% exact match vs 60.7% on llama.cpp with the same weights). Nothing warned before or during the run. Evidence: `summonr-lab-data/runs/loom/REPORT.md`.
- **Output limits.** Summonr sent the whole remaining token essence (12000) as `max_tokens`; llama.cpp clamps, Loom rejects with HTTP 400. Fixed separately by the per-provider `max_output_tokens` cap (task `provider-output-cap`), which this design builds on.

New engines keep arriving (Loom, Inkling on a new llama.cpp, whatever is next). The owner wants a "docking ring": a standard way to bring an engine in that says what it actually does before a ritual relies on it.

Success: an engine that ignores schemas, seeds or output caps is caught by one owner command before a benchmark or ritual runs on it, and a run never relies silently on a capability the engine lacks.

## Goals

- The owner declares a provider's capabilities in `config.yaml` (its **attunement**).
- `summonr attune <provider>/<model>` (plain spelling `summonr probe ...`) probes the live engine with a few small requests and reports, per capability, what was declared and what was observed.
- Runs act on the declared attunement: never send a schema to an engine declared not to enforce it and then trust the result as if it had.
- The run's evidence states which attunement it ran under, so a result can be traced to "schema enforced by the engine" vs "schema carried in the prompt".

## Non-goals

- Discovering a model's context length or sizing prompts to it (stays in `book/src/not-built-yet.md`, "Automatic context-window sizing").
- Model quality evaluation: that is what assays and drills are for. Attune checks protocol behavior, not answers.
- Rewriting the config. Attune never writes `config.yaml`.

## Anti-goals (a failure even if it works)

- **A probe becoming the authority.** Observations inform the owner; only the owner's declaration governs runs.
- **Silent substitution.** If the engine cannot enforce a schema, Summonr must not quietly switch to prompting for it; the owner declares `schema: prompt` and the evidence says so. (AGENTS.md: do not silently substitute.)
- **Breaking every existing config.** Providers declared before this feature must keep working.

## Constraints

- Nothing is inferred (AGENTS.md): unknown attunement keys or values are config errors.
- Authority stays in code outside the model; capability checks live beside the backend request builders (`src/backend.rs`), not in prompts.
- New verb `attune` needs a keyword and a plain spelling (`probe`) with a paired test in `src/grammar.rs`.
- Probes are real model calls: they cost tokens and time, so they are few and tiny, and run only when the owner (or an agent) asks.

## Approaches considered

- **A. Owner declares, attune verifies (chosen).** Declaration in config governs; `attune` reports mismatches and can print a suggested `attunement:` block for the owner to paste. Fits "nothing inferred" and owner authority.
- **B. Attune writes the profile into state, runs consult it.** Smoother, but a probe becomes the authority, and a profile silently goes stale if the engine behind a URL is swapped. Rejected.
- **C. Declaration only, no probe.** Smallest, but would not have caught Loom: the owner had no way to know it ignored schemas. Rejected.

## Design

**Config.** An optional `attunement:` block on an HTTP provider (`openai`, `anthropic`, `ollama`; not `command`):

```yaml
providers:
  loom:
    kind: openai
    url: http://127.0.0.1:18491
    max_output_tokens: 1024        # already built (provider-output-cap)
    attunement:
      schema: none                 # enforced | prompt | none
      seed: honored                # honored | ignored
```

- `schema: enforced`: today's behavior (send `response_format` / `format`).
- `schema: prompt`: Summonr does not send the schema field; it appends the schema to the step's prompt in a fixed, documented form, then validates the output exactly as today. Evidence records `schema_carried: prompt`.
- `schema: none`: a ritual step with a schema is refused on this provider at preview and at run (exit 2, naming the provider and the step). Steps without a schema run normally.
- `seed: ignored`: a ritual that passes a `seed` setting to this provider gets a preview warning and an evidence note that the seed was not honored; it is not refused.
- Per-model overrides: `attunement.models: {<model>: {schema: ..., seed: ...}}` overrides the provider-level values for that model (engines and aggregators that host several models can differ per model). `attune` prints its suggestion at whichever level the probed model needs. *(Builder-check call: included now so adding it later does not break configs.)*
- Kinds: `attunement` applies to `openai` and `ollama`. On `anthropic` it is a config error for now: that builder sends no schema and checks output afterward (`constrained: false`), and rejects `seed`; its evidence already says so. *(Builder-check call.)*
- One choke point: every path that builds a model request (ritual steps, sessions, `io`, record/replay) applies the declared attunement in the backend request builders. Because `schema: prompt` and `schema: none` change the request itself, cassettes recorded under another attunement miss on replay, as they should, and the attunement is part of the model fingerprint so changing a declaration shows as drift in evals. *(Builder-check call.)*
- No `attunement:` block: **unattuned**. Runs behave as today; preview and run evidence say `attunement: undeclared`, so the gap is visible without breaking existing configs.

**`summonr attune <provider>/<model>`** (plain: `probe`), `--json` supported:

| Probe | How | Observed value |
|---|---|---|
| schema | Three trials of: one request with a one-field schema whose key name appears nowhere in the prompt; valid object with that key = `enforced`. If not, repeat with the schema in the prompt; valid = `prompt`, else `none`. The trials must agree; if they do not, the result is `inconclusive`. | `enforced` / `prompt` / `none` / `inconclusive` |
| seed | Sampling at `temperature: 1`: the same short open-ended request twice with one seed, then once with another. Same-seed outputs differ = `ignored`. Same-seed identical and different-seed different = `honored`. All three identical = `inconclusive` (the engine may decode greedily whatever is asked). | `honored` / `ignored` / `inconclusive` |
| output cap | One request at the declared `max_output_tokens` (if set); HTTP error = mismatch. | `accepted` / `rejected (status, message)` |

Output: per capability, declared vs observed and `match` / `mismatch` / `undeclared`; a suggested `attunement:` block; the engine's self-reported identity (`/v1/models` or equivalent) and the token cost of the probes. Comparison, per capability, with the order `none < prompt < enforced` and `ignored < honored`: observed below declared is a **mismatch**; observed above declared is **exceeds** (reported, not an error: the owner chose to rely on less). Exit 0 when nothing mismatches, 12 (drifted) on any mismatch, 13 (inconclusive) when a declared capability's probe was inconclusive and nothing mismatched, 8 if the engine is unreachable.

**Agents (owner decision 2026-12-04: maximum freedom, properly secured).** Familiars may attune, through the same building blocks that secure everything else rather than a special case:
- Probes run as a summon: they spend essence (tokens and, where priced, cost) like any model step, so ritual and familiar essence limits bound them, and an unpriced paid provider is refused when a cost limit applies, exactly as for runs.
- A familiar uses `attune_provider` only for providers the owner allows it, granted with the existing allow/familiar machinery and enforced in `src/reagent.rs`. The owner's own CLI and MCP session need no grant.
- Every attune leaves an evidence record (who asked, which provider/model, the probes and their cost).
- Reading results is free; changing a declaration in `config.yaml` stays the owner's.

## Left to the builder

- Where the observation is kept (an evidence record per attune run, keyed by provider, model and engine identity, is preferred over nothing), and whether `preview` shows the last observation beside the declaration.
- The exact schema-in-prompt text for `schema: prompt`, as long as it is fixed, documented, and recorded in evidence.
- Probe prompt wording and the tiny schema used, as long as both are fixed so results are comparable across engines.
- Docs: provider config reference, a book page for attune, and the help/grammar tables.
- Tests: offline with mock backends that enforce, ignore and reject; the Loom case (schema ignored) as a fixture.
- Report any Summonr gap met along the way against `book/src/not-built-yet.md`.
