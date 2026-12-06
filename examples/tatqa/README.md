# TAT-QA arithmetic example

Let the model pick cells and write an arithmetic expression; let deterministic code verify that every number appears in the report and compute the answer.

## Attribution and license

- Benchmark data: **TAT-QA** (Fengbin Zhu, Wenqiang Lei, Youcheng Huang, Chao Wang, Shuo Zhang, Jiancheng Lv, Fuli Feng, Tat-Seng Chua, *TAT-QA: A Question Answering Benchmark on a Hybrid of Tabular and Textual Content in Finance*, ACL 2021). Dataset licensed under **CC BY 4.0**; upstream repository code under the **MIT License** (`https://github.com/NExTplusplus/TAT-QA`).
- Sample selection rule: `sample-5.json` contains the **first 5 arithmetic questions** of the pre-registered 300-question test sample (seed `20261205`), fixed before inspecting any model output.

## Why `tatqa-calc.py` is a configured `cmd`

Summonr's built-in `data.arithmetic` operates on signed 64-bit integers. Evaluating arbitrary parenthesized decimal expressions with 40-digit `Decimal` precision, `ROUND_HALF_UP` to 2 decimal places, and regex grounding against raw financial tables is cleaner and more exact in `tatqa-calc.py`, invoked read-only via the `cmd` reagent (`cmd.read`).

## Files

- `tatqa.yaml` — single-question ritual (`tatqa-summonr`)
- `tatqa-demo.yaml` — 5-question batch ritual (`tatqa-demo`) used by `summonr demo` (replay) and `summonr demo --benchmark` (live)
- `tatqa-calc.py` — deterministic expression evaluator and grounding checker
- `sample-5.json` — the 5 pre-registered test questions
- `gemma-4-26b-sample.cassette.json` — real recorded run on local Gemma 4 26B (2026-12-05), replayed offline when `summonr demo` finds no model
