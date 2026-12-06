# A panel of judges

When a single model evaluates work—a patch, a triage decision, or a claim—it can be confidently wrong, or an adversarial input can be tuned to its quirks. A **panel of judges** applies the core idea from Venice's 1268 Doge election (analyzed by Mowbray & Gollmann, 2007) in one round:

1. **Draw after the work exists (`lot.draw`).** The core draws 5 judges from a declared pool using multi-source CSPRNG randomness bound to the run and inputs, with `distinct_by: item.family` so no two judges come from the same model family.
2. **Vote blind in parallel (`each` + `one_of` / `choose`).** Each drawn judge runs on its own model and never sees the other judges' votes.
3. **Count in pure code (`data.filter` / `data.count`).** A 4-of-5 supermajority (⌈3c/4⌉) approves automatically; anything short of 4 of 5 is held for the owner's explicit approval (`hold: true`).

## Worked example

```yaml
ritual: panel-gate
description: Draw 5 judges from distinct model families, vote blind in parallel, and hold the write unless 4 of 5 pass.
inputs:
  root: {type: string}
  note_path: {type: string}
  claim: {type: string}
  pool:
    type: list
    default:
      - {model: "ollama/qwen3:4b", family: "qwen"}
      - {model: "ollama/qwen2.5:7b", family: "qwen"}
      - {model: "ollama/gemma3:4b", family: "gemma"}
      - {model: "ollama/llama3.2:3b", family: "llama"}
      - {model: "ollama/mistral:7b", family: "mistral"}
      - {model: "ollama/phi4-mini:3.8b", family: "phi"}
    schema:
      type: array
      items:
        type: object
        required: [model, family]
        properties:
          model: {type: string}
          family: {type: string}
requires:
  - {reagent: file, action: write_text, on: {under: "${inputs.root}"}}
mana: {requests: 5, tool_calls: 20, time: 3m}
steps:
  - id: panel
    operation: lot.draw
    arguments:
      from: "${inputs.pool}"
      count: 5
      distinct_by: item.family

  - id: votes
    each: j in steps.panel.output.drawn
    parallel: 5
    steps:
      - id: vote
        model:
          one_of:
            - ollama/qwen3:4b
            - ollama/qwen2.5:7b
            - ollama/gemma3:4b
            - ollama/llama3.2:3b
            - ollama/mistral:7b
            - ollama/phi4-mini:3.8b
          choose: "${j.model}"
          instructions: Judge whether the claim is supported. Return pass, fail, or abstain.
          prompt: "${inputs.claim}"
          schema:
            type: object
            required: [verdict, reason]
            additionalProperties: false
            properties:
              verdict: {type: string, enum: [pass, fail, abstain]}
              reason: {type: string}

  - id: passes
    operation: data.filter
    arguments:
      values: "${steps.votes.output}"
      predicate: item.outputs.vote.verdict == "pass"

  - id: pass_count
    operation: data.count
    arguments: {value: "${steps.passes.output}"}

  - id: needs_review
    operation: data.compare
    arguments: {left: "${steps.pass_count.output}", right: 4, operator: lt}

  - if: not steps.needs_review.output
    then:
      - id: write_approved
        operation: file.write_text
        arguments:
          root: "${inputs.root}"
          path: "${inputs.note_path}"
          text: "APPROVED (${steps.pass_count.output}/5, seed ${steps.panel.output.seed}): ${inputs.claim}\n"
    else:
      - id: write_held
        operation: file.write_text
        hold: true
        arguments:
          root: "${inputs.root}"
          path: "${inputs.note_path}"
          text: "NEEDS REVIEW (${steps.pass_count.output}/5, seed ${steps.panel.output.seed}): ${inputs.claim}\n"

output_schema:
  type: object
  required: [pass_count, seed, sources, held]
  additionalProperties: false
  properties:
    pass_count: {type: integer}
    seed: {type: string}
    sources: {type: array, items: {type: string}}
    held: {type: boolean}
return:
  pass_count: "${steps.pass_count.output}"
  seed: "${steps.panel.output.seed}"
  sources: "${steps.panel.output.sources}"
  held: "${steps.needs_review.output}"
```

## Why every boundary is enforced in code

- **Closed candidate set (`one_of` + `choose`):** a bare template in `model.name` (such as `name: "${j}"`) is refused at compile time. Listing every candidate in `one_of` ensures `compile`, `rehearse`, and RBAC model checks see every model the panel can invoke, and any runtime value outside `one_of` is refused before inference.
- **Recorded randomness (`lot.draw`):** `lot.draw` is a non-pure read (`random draw, recorded`), never a `data.*` op. Its full `{drawn, seed, sources}` output is stored in the run's evidence and in cassettes, so `--replay --strict` reproduces the exact panel offline.
- **No silent relaxation:** if `pool` contains fewer than 5 distinct families, `lot.draw` fails rather than seating two judges from the same family.

Next: [The `lot` reagent](../../reagents/lot.md) · [Assays and drift](assays.md) · [Cassettes](../necromancy/cassettes.md).
