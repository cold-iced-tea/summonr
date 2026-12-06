# TAT-QA: let code do the arithmetic

When a financial question asks for a percentage change or an average over a table, asking a language model to do the arithmetic in its head wastes tokens and drops accuracy. In Summonr, the model picks the cells and writes a short arithmetic expression; deterministic code verifies that every number actually appears in the report and computes the answer.

## 300-question benchmark (local Gemma 4 26B)

Public benchmark: [TAT-QA](https://github.com/NExTplusplus/TAT-QA) (Zhu et al., ACL 2021, dataset CC BY 4.0, upstream code MIT), **arithmetic questions only**, scored with the official `tatqa_metric` exact match (both number and scale must match). Samples were pre-registered before any run: dev 150 (seed `20261204`) and test 300 (seed `20261205`), **scored once**. All three rituals ran on the same local Gemma 4 26B server at temperature `0`:

| Method | What the model does | Test 300 EM (95% CI) | Tokens / question | Time / question | Unusable answers |
| --- | --- | --- | --- | --- | --- |
| `direct` | answers in one call | 53.0% (47.7–58.7) | 657 | 0.5 s | 0 |
| `cot` | reasons step by step, then answers | 57.3% (52.0–63.0) | 2,912 | 16.3 s | 38 (hit 16k cap) |
| **Summonr** | picks cells + expression; code checks grounding & computes | **78.0% (73.0–82.3)** | **874** | **0.7 s** | 2 (1 invalid, 1 failed) |

Paired on the same 300 test questions: Summonr vs `direct` was 85 only-Summonr right vs 10 only-direct (McNemar $p \approx 6 \times 10^{-16}$); Summonr vs `cot` was 85 vs 23 ($p \approx 1.5 \times 10^{-9}$). Summonr used 0.3× `cot`'s tokens and ran ~23× faster.

### Caveats

- **One local model, arithmetic questions only:** tested on Gemma 4 26B on TAT-QA's arithmetic subset; results will vary on other models and non-arithmetic tasks.
- **Tuning asymmetry:** Summonr's ritual was tuned once on the 150-question dev set (`v1` → `v2`) before freezing for test 300; `direct` and `cot` were not tuned on dev.
- **Remaining error mode:** on unitless gold answers (`scale: ""`), Summonr sometimes attaches the table's unit (`thousand`/`million`) to a ratio or count.

## Why the calculator is a configured `cmd`

Summonr's built-in `data.arithmetic` handles signed 64-bit integers. Evaluating arbitrary parenthesized decimal expressions with 40-digit `Decimal` precision, `ROUND_HALF_UP` rounding to two decimal places, and regex grounding against raw financial tables is handled by `examples/tatqa/tatqa-calc.py`, declared as a read-only `cmd` reagent (`cmd.read` on `command=tatqa-calc`).

## The ritual (`examples/tatqa/tatqa.yaml`)

```yaml
language_version: 1
ritual: tatqa-summonr
inputs:
  question: string
  context: string
model: ollama/qwen3:4b
settings: {temperature: 0}
reagents:
  cmd: {select: [read]}
  data: {select: [parse_json, count, assert]}
requires:
  - {reagent: cmd, action: read, on: {command: tatqa-calc}}
mana: {requests: 1, tokens: 12000, tool_calls: 6, time: 3m}
steps:
  - id: plan
    model:
      instructions: |
        Do not calculate. Write the calculation as an arithmetic expression using only
        numbers copied exactly from the report, + - * / and parentheses.
        Also give the scale (none, thousand, million, billion, percent).
      prompt: |
        ${inputs.context}

        QUESTION: ${inputs.question}
      schema:
        type: object
        required: [expression, scale]
        additionalProperties: false
        properties:
          expression: {type: string, maxLength: 300}
          scale: {type: string, enum: [none, thousand, million, billion, percent]}
  - id: calc
    operation: cmd.read
    arguments:
      command: tatqa-calc
      params: {expression: "${steps.plan.output.expression}", context: "${inputs.context}"}
  - id: result
    operation: data.parse_json
    arguments:
      text: "${steps.calc.output.stdout}"
      schema:
        type: object
        required: [value, rounded, numbers, ungrounded]
        properties:
          value: {type: number}
          rounded: {type: number}
          numbers: {type: array, items: {type: string}}
          ungrounded: {type: array, items: {type: string}}
  - id: ungrounded
    operation: data.count
    arguments: {value: "${steps.result.output.ungrounded}"}
  - if: steps.ungrounded.output > 0
    then:
      - id: refuse
        operation: data.assert
        arguments:
          condition: false
          message: "the expression uses a number that is not in the report"
return:
  answer: "${steps.result.output.rounded}"
  scale: "${steps.plan.output.scale}"
  expression: "${steps.plan.output.expression}"
  numbers: "${steps.result.output.numbers}"
```

## Try it now (replay or live)

The bundled 5-question sample (`examples/tatqa/sample-5.json`) is the **first 5 questions** of the pre-registered test 300 sample—fixed by rule before inspecting results.

- **Without a model (offline cassette replay):** run `summonr demo`. When no model is found, Summonr replays the real recorded Gemma 4 26B cassette (`examples/tatqa/gemma-4-26b-sample.cassette.json`), verifies the cassette and receipt chain with zero model calls, and exits `0`.
- **With your own model (live):** run `summonr demo --benchmark --model ollama/qwen3:4b`.

```console
$ summonr demo
No model found: replaying a real recorded run (Gemma 4 26B, 2026-12-05). Get a model to run it live: https://github.com/cold-iced-tea/summonr/blob/master/book/src/start/install.md#connect-a-model

[1/5] What is the change in balance between 2017 and 2018 at January 1?
  Model picked: [1271, 276] -> expression: 1271 - 276
  Code computed: 995 thousand  |  Gold: 995 thousand  [MATCH]

[2/5] What is the revenue from Canada in 2019 as a percentage of the total revenue in 2019?
  Model picked: [9815, 363800, 100] -> expression: 9815 / 363800 * 100
  Code computed: 2.70 percent  |  Gold: 2.70 percent  [MATCH]

[3/5] What is the percentage change in total segment net revenues between 2018 and 2019?
  Model picked: [5969, 6835, 6835, 100] -> expression: (5969 - 6835) / 6835 * 100
  Code computed: -12.67 percent  |  Gold: -12.67 percent  [MATCH]

[4/5] What is the average FY19 individual payout amount?
  Model picked: [0, 487500, 109648, 152172, 213600, 5] -> expression: (0 + 487500 + 109648 + 152172 + 213600) / 5
  Code refused:  invalid output: the expression uses a number that is not in the report  |  Gold: 192584 (none)  [REFUSED]

[5/5] How much did the level 1 FVOCI change by from 2018 year end to 2019 year end?
  Model picked: [74707, 41578] -> expression: 74707 - 41578
  Code computed: 33129 million  |  Gold: 33129 million  [MATCH]

Sample score (first 5 of pre-registered TAT-QA test 300): 4/5 exact match (1 grounded-check refusal).
Receipt: verified (1 epitaphs). Cassette: verified (0 live model calls).
```

Notice question 4: the divisor `5` is not in the calculator's small constant list (`{1, 2, 3, 4, 12, 100, 1000}`), so the grounding check refuses the item rather than silently trusting an unverified number.

Next: [Cassettes (record and replay)](../schools/necromancy/cassettes.md) · [`cmd` reagent](../reagents/cmd.md) · [An AI on-call engineer](on-call.md).
