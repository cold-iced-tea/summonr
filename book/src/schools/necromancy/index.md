# Necromancy, the art of raising the dead

> *The thoughts of all men arise from the darkness. If you are the movement of your soul, and the cause of that movement precedes you, then how could you ever call your thoughts your own? How could you be anything other than a slave to the darkness that comes before?*
>
> — R. Scott Bakker

**Every run is data you keep.** Without adding any logging code, every Summonr run leaves behind a durable, content-hashed record of what went in, what the model saw and answered, what tools ran, and how you decided held writes—ready to inspect, replay offline, branch from checkpoints, or sample into test sets.

## What every run leaves behind today

Stored locally in `$SUMMONR_HOME/state/summonr.db` and readable via `summonr record RUN --json`, `summonr logs RUN --json`, `summonr history`, and MCP `get_record`:

- **Run summary:** run ID, ritual name/version/content hash, model ID, outcome, timestamps, request/token counts, typed `inputs`, `mana`, `result` (including `partial`), and `error`.
- **Per-step events:** exact outgoing model `payload` (instructions, prompt, schema, `max_tokens`), parsed/raw model reply, token usage, attunement, and every reagent operation's arguments, effect, and evidence.
- **Human decisions:** every held `petition` stores its proposed arguments, the model's `because` reasoning, and your final decision (`applied`, `denied`, or `stale`).
- **Signed receipts & checkpoints:** fingerprint-only Ed25519 **epitaphs** (`summonr receipt RUN`, `reveal`, `export`) and durable step checkpoints powering `summonr resume` (`revive`) and `summonr recast RUN STEP` (branching from an earlier step of an ended run).

## Built today

- **[Cassettes (record and replay)](cassettes.md):** `--record` live runs to JSON and `--replay` (`--strict` exit `12`) offline with writes simulated.
- **Records, history, and receipts:** `record`/`elegy`, `logs`/`ledger`, `history`/`graveyard`, `receipt`/`epitaph` (`reveal`, `export`), `resume`/`revive`, and `recast`.
- **Gleaning:** `summonr glean RITUAL N` (`sample`) turns real past runs into deduplicated unlabeled YAML assay cases ([Experiments and gleaning](../alchemy/experiments.md)).

- **[Dataset export](dataset.md):** `summonr dataset export FILE` (keyword `exhume`) writes one JSONL line per model step (or one per labelled run that made no model call): the run's inputs, the exact request, the parsed and raw answer, usage, outcome, and your petition decisions and assay verdicts as labels. `--fingerprints-only` keeps digests instead of text.

## Next (not built yet)

> **Not built yet:**
> - **Training formats beyond JSONL** (chat-message and preference-pair layouts built from your decisions).
> - **PII redaction before export** and **PROV-O provenance export** — see [What is not built yet](../../not-built-yet.md).
