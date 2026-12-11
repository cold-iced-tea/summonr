# 4. Asking a model

> *The lord whose oracle is in Delphi neither speaks nor conceals, but gives a sign.*
>
> — Heraclitus

Parsing lines belongs in code. Deciding whether a note is urgent belongs to a model—bounded by a JSON schema and allowed to **abstain** (explicitly decline to decide, which blocks any downstream writes in its scope). When a reply violates the schema, Summonr stops the run as `invalid` (exit `11`); when `abstain_if` triggers, it stops cleanly as `abstained` (`KEPT SILENCE`, exit `0`) instead of forcing a guess.

See [Schemas and abstention](../language/schemas.md) and [Outcomes and exit codes](../language/outcomes.md) for the exact rules.

## Hand this to your agent

> Read [Schemas and abstention](../language/schemas.md) and [Outcomes and exit codes](../language/outcomes.md).
>
> 1. Draft `morning-brief.yaml` as a single-note classifier (`model: ollama/qwen3:4b`, `settings: {temperature: 0}`, `mana: {requests: 1, tokens: 2000, time: 60s}`) whose `classify` model step enforces a JSON schema with required `priority` (`urgent | normal | abstain`) and `reason` (`string`), and sets `abstain_if: output.priority == "abstain"`.
> 2. **MCP-only:** call `compile_ritual` and `propose_ritual`, wait for me to run `proposal accept`, then call `run_ritual` (`name: "morning-brief"`) on both notes below. **Separate-user shell:** run `summonr compile` and hand me the file to `inscribe --replace` and `run`.
> 3. Test both cases (adding `--model <provider>/<model>` if using a provider other than Ollama):
>    - `"Production database root partition is at 96% and backups just failed."` → expect `outcome: "returned"`, `priority: "urgent"`.
>    - `"Remember the thing from Tuesday?"` → expect `outcome: "abstained"` and a withheld result (`{"withheld": true}`): an abstention returns no data.
> 4. Report both outcomes, reasons, and token counts back to me.

## What the ritual and commands look like

```yaml
language_version: 1
ritual: morning-brief
description: Classify one morning-brief note as urgent, normal, or abstain.
inputs:
  note: {type: string}
model: ollama/qwen3:4b
settings: {temperature: 0}
mana: {requests: 1, tokens: 2000, time: 60s}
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

*(Use `--replace` to save a new version of an existing ritual name. Pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server configured as `gemma/local-worker`; `release ... not applicable (stateless HTTP backend)` means Summonr only sends unload requests to stateful servers like Ollama.)*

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
* ELEGY AT REST (returned) · 00:00 · 1 request · 117 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)

$ summonr run morning-brief --arg note="Remember the thing from Tuesday?" --wait
{
  "withheld": true
}
* ELEGY KEPT SILENCE (abstained) · 00:00 · 1 request · 111 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

## You do this yourself

No authority decision is needed yet: `morning-brief` still holds zero tool grants and cannot touch files or external services. Decide whether the model's `abstain` threshold matches what you want routed to a human queue.

## Checkpoint

Verify that the clear outage note ends `returned` (`priority: "urgent"`) and the vague note ends `abstained` (`ELEGY KEPT SILENCE`, exit `0`) with the result `{"withheld": true}`, both using one request. What the model said when it abstained stays in the run record: `summonr record ID` shows it to you, and to no other caller.

*(To unit-test ritual branching offline without hitting a model server, see [Chapter 8: Testing](08-testing.md).)* Next, see how hard per-run ceilings stop runaway batches in [Chapter 5: Mana](05-mana.md).
