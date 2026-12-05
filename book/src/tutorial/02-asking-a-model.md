# 2. Asking a model

Parsing lines belongs in code. Deciding whether a note is urgent belongs to a model—bounded by a JSON schema and allowed to **abstain** (explicitly decline to decide, which blocks any downstream writes in its scope).

## Add a model step with a schema and `abstain_if`

Replace `morning-brief.yaml` with this version that classifies one note:

```yaml
language_version: 1
ritual: morning-brief
description: Classify one morning-brief note as urgent, normal, or abstain.
inputs:
  note: {type: string}
model: ollama/qwen3:4b
settings: {temperature: 0}
essence: {requests: 1, tokens: 2000, time: 60s}
steps:
  - id: classify
    model:
      instructions: >-
        Classify the note as urgent (production outage, data loss, security),
        normal (routine work or FYI), or abstain (too vague or missing context to judge).
        Return JSON with priority and a short reason.
      prompt: "${inputs.note}"
      schema:
        type: object
        additionalProperties: false
        required: [priority, reason]
        properties:
          priority: {type: string, enum: [urgent, normal, abstain]}
          reason: {type: string}
      abstain_if: output.priority == "abstain"
return:
  priority: "${steps.classify.output.priority}"
  reason: "${steps.classify.output.reason}"
```

Notice three things:

- **`model: ollama/qwen3:4b`**: the model backend for this ritual. Pass `--model <provider>/<model>` on `summonr run` to use any other configured provider (OpenAI-compatible, Anthropic, or a custom `providers:` entry in `config.yaml`).
- **`schema`**: Summonr checks the model's reply against this JSON schema before any later step sees it. A reply that fails to parse or violates the schema ends the run as `invalid` (exit 11).
- **`abstain_if`**: a condition over the step's own output (`output.<field>`). When true, the run ends `abstained` (`KEPT SILENCE`, exit 0) instead of forcing a guess.

## Run a clear case and an abstention

Re-inscribe with `--replace` and run both a clear urgent note and a vague note. *(Pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server configured as `gemma/local-worker`; phrasing and token counts vary by model.)*

```console
$ summonr inscribe morning-brief.yaml --replace
Inscribed morning-brief as version 2.
  hash       ba5116c86d08f19e862378fb8087375da04b3576bd27e1c99fa99b76c87d4d1e
  classify                               read              gemma/local-worker · probabilistic
                                         ↳ output is a model's claim; its structure is checked

$ summonr run morning-brief --arg note="Production database root partition is at 96% and backups just failed." --wait
{
  "priority": "urgent",
  "reason": "High risk of production outage due to imminent disk exhaustion and loss of data redundancy following backup failure."
}
* ELEGY AT REST (returned) · 00:00 · 1 requests · 117 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)

$ summonr run morning-brief --arg note="Remember the thing from Tuesday?" --wait
{
  "priority": "abstain",
  "reason": "The note is too vague and lacks context to determine if it refers to a critical issue or routine work."
}
* ELEGY KEPT SILENCE (abstained) · 00:00 · 1 requests · 111 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

Both exit with code `0`, but the **elegy** (run record) distinguishes `returned` from `abstained` so callers can route abstentions to a human queue.

*(To unit-test ritual branching without hitting a model server, see offline drills and replay in [Chapter 7: Testing](07-testing.md).)*

Next, see how hard per-run ceilings stop runaway batches in [Chapter 3: Mana](03-mana.md).

---

*Replaces `examples/02-first-judgment.md`.*
