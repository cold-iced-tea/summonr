# Working on Summonr

Summonr is a Rust CLI and background service (the core) for invoking models as bounded capabilities. Read `README.md` and `docs/status-and-boundaries.md` first: they list what is built and what is not.

## Build and test

```bash
cargo build
cargo test --workspace
```

## Drive it without touching the user's real state

```bash
cargo build
./target/debug/summonr demo --model ollama/qwen3:4b   # requires a real model (Ollama, OpenAI-compatible, or Anthropic); cleans up its ephemeral SUMMONR_HOME
```

Or drive it manually in an isolated temp home:

```bash
export PATH="$PWD/target/debug:$PATH"
export SUMMONR_HOME="$(mktemp -d)"
summonr inscribe tests/fixtures/rituals/classify-message.yaml
summonr inscribe tests/fixtures/rituals/inbox-triage.yaml
summonr allow inbox-triage --from mail --all --on folder=Inbox
summonr run classify-message --arg text="your receipt" --model mock/keyword --wait --json
summonr core stop               # when finished
```

- `mock/keyword` is a deterministic backend that needs no model. Use it for anything that does not test real classification.
- A real model needs Ollama (or an OpenAI-compatible/Anthropic provider configured in `config.yaml`); set `ollama_url` / `OLLAMA_HOST` and use `--model ollama/<name>`.
- Use the flag spelling and `--json`. Output is one envelope: `{schema_version, ok, outcome, data, error, warnings}` (`outcome` carries the run or drill verdict independently of transport `ok`). Exit codes: 2 invalid, 3 not found, 4 not authorized, 5 conflict, 6 held, 7 wait timeout, 8 core unavailable, 10 exhausted, 11 failed, 12 drifted, 13 inconclusive, 14 drill cases failed, 15 verification failed.
- `summonr help` shows the command groups. `summonr help all` lists every command and clause in both spellings.

## Using it as a tool

`summonr mcp` is an MCP server over stdio (or HTTP via `summonr mcp http ADDR:PORT`). Its tools are `list_rituals`, `describe_ritual`, `preview_ritual`, `attune_provider`, `run_ritual`, `simulate_ritual`, `record_ritual`, `replay_ritual`, `check_run`, `get_record`, `stop_run`, `list_held_actions`, `explain_held_action`, `verify_retrieval_shadow`, `list_fences`, `list_pacts`, `describe_pact`, `call_pact`, `check_pact_call`, `compile_ritual`, `propose_ritual`, `transmutation_candidates`, `learn_cantrip`, `list_cantrips`, `cast_cantrip`, `forget_cantrip`, `drill_ritual`, and per-ritual projected `ritual_<name>` tools; a familiar (`summonr mcp --name NAME` / `mcp as NAME`) sees only the rituals and pacts its owner allowed. An agent may submit a draft for owner review. Proposal decisions, inputs marked `user_only`, grants, and approval of held actions belong to the user; report them instead of working around them.

## Deterministic work and inference

Prefer deterministic methods whenever the task has explicit rules: parsing, calculation, validation, authority, and execution belong in code. Reserve bounded model calls for reasoning and judgment that those methods cannot supply, then return to deterministic checks. Do not equate deterministic output with semantic correctness, or model confidence with authority.

- `data` operations are pure: no filesystem, network, clock, randomness, or model calls. Preserve that boundary.
- A deterministic-only ritual can enforce `mana.requests: 0`, including through child rituals.
- Expose the deterministic/probabilistic boundary in contracts and evidence; do not silently substitute a model for an algorithm or vice versa.
- `summonr compile FILE --json` validates offline. `python3 -B scripts/check_offline.py` uses mock inference and isolated state.

## Rules of the design

- Nothing is inferred. Unknown inputs, missing grants, duplicate clauses and ambiguous references are errors, never guesses.
- Authority is enforced through `Core::authorize` (`crates/summonr-core/src/core/principal/authorize.rs`) and reagent scope checks (`crates/summonr-reagents/src/reagent.rs`), outside the model. Do not move a check into a prompt.
- Every clause needs both a keyword and a flag spelling, with a paired test in `src/grammar.rs`.
- Report gaps against the "Not built yet" table in `book/src/not-built-yet.md` instead of working around them.
