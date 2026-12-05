# Agents as Summonr's Customers: Implementation Plan

> **For agentic workers:** Coordinated by launch-review (Claude, Herdr pane w6:p2) acting as project manager. Every task is posted and verified through herd (`colony.herd`). Your contract prompt names your owned files and how you will be checked. Edit nothing else. Do not commit in the Summonr repository.

**Goal:** Make Summonr something agents use every working day, and turn that use into labeled data that measures and improves it.

**Architecture:** Five workstreams: (A) a familiar identity for every agent, set up by the owner; (B) herd's verify step as a deterministic Summonr ritual; (C) measured quality in `describe_ritual`; (D) labeled data and benchmark runs in `~/Work/summonr-lab-data`; (E) a gap report on what agents still lack. The PM writes the hidden checks and runs them through herd; agents build.

**Tech Stack:** Rust (Summonr core), Summonr ritual YAML, Python 3.14 standard library (herd, generators), Herdr.

**Spec:** this plan plus the agent-insights summary from the 2026-12-04 session. The herd contract is `~/Projects/colony/docs/superpowers/specs/2026-12-04-herd-design.md`.

## Global Constraints

- AGENTS.md rules hold: nothing inferred; authority stays in `src/reagent.rs`; every new clause gets a keyword and a flag spelling with a paired test in `src/grammar.rs`.
- No commits or pushes in the Summonr repository; the working tree is shared and uncommitted. Commits in `~/Work/summonr-lab-data` (PM-owned, separate repo) are allowed.
- Never touch the user's real Summonr state: tests and checks use `SUMMONR_HOME="$(mktemp -d)"` and `summonr core stop`. The only exceptions are the owner actions in Task A1, which the user runs.
- Grants, `familiar new/allow`, `config.yaml` commands and petition decisions belong to the user. Prepare them; never run them.
- A label comes from code, a hidden key, or a reviewed run. It never comes from the model under test.
- One owner per file at a time. Shared dirty files (`src/core.rs`, `src/mcp.rs`, `desktop/src/main.rs`) are assigned to at most one agent, for one task, with an exact edit site.
- Agents: Gemini `preview-ux` (main builder); Codex Sol `w6:p1` (small, precise tasks; near its weekly limit, so the PM reassigns its work to Gemini if it stops); the pi agent `local-worker` was retired on 2026-12-04 at the user's direction; its model (Gemma 4 26B A4B, llama-server unit `summonr-herdr-local.service`, OpenAI-compatible at 127.0.0.1:18482) is now the benchmark subject, called through Summonr itself.

## Review Focus

1. A familiar may see only allowed rituals. Task B's ritual must be callable by a familiar with no write authority, and must answer "not found" for one that was never allowed. Pinned in B1's check.
2. Baseline present but recorded in the other mode (simulated or live): describe must show the mode, so an agent does not compare unlike numbers. Pinned in C1's test.
3. Grammar changes after cases were generated: cases carry `source_sha256`, and a stale batch must be refused, not scored. Pinned in D1's check.
4. A pane answer with duplicate `Qn:` lines: the scorer takes the last and records that duplicates were present. Pinned in D1's check.
5. Help examples that need a running core: classification must not start the user's core or leave a core running. Pinned in D2's check (temp home and `core stop`; the check asserts no core socket remains).

---

### Task A1: A familiar identity for every agent (owner action, prepared by PM)

**Files:**
- Create: `~/Work/summonr-lab-data/docs/agent-identities.md`

**Interfaces:**
- Produces: familiars `codex`, `gemini`, `pi`, each allowed only `repo-status` at first. Later tasks add allowed rituals by owner action.

- [ ] **Step 1:** PM writes the exact owner commands: `summonr familiar new codex|gemini|pi`, `summonr familiar allow NAME repo-status`, and each agent's MCP registration (`codex mcp add summonr -- summonr mcp --name codex`; Gemini and pi per their configuration docs, found by the PM, not guessed).
- [ ] **Step 2:** The user runs them. This is not a blocker for other tasks.
- [ ] **Step 3: Verify** with `summonr familiar list --json`, which should show all three, unrevoked. Each agent calls `list_rituals` and sees only `repo-status`.

### Task B1: `herd-verify` ritual: a check as a receipt (Gemini)

**Files:**
- Create: `examples/11-herd/herd-verify.yaml`, `examples/11-herd/herd-verify.drill.yaml`, `examples/11-herd/config.example.yaml`, `examples/11-herd/README.md`

**Interfaces:**
- Consumes: the `git` reagent (`git.status`) and `cmd.read` over an owner-defined command (`book/src/reference/capabilities.md`, `book/src/guides/repositories.md`).
- Produces: ritual `herd-verify`, inputs `{repo: string, check: string}`, where `check` names an owner-defined command, never a shell string. Returns `{passed: bool, exit: int, tail: string, changed: list}`. `essence: {requests: 0}`. Effects are read-only.

- [ ] **Step 1:** Write the drill first: one passing command, one failing command, and one unknown command name (refused as invalid, exit 2).
- [ ] **Step 2:** Write the ritual and the example config, whose `commands:` allowlist has `herd-pass: true` and `herd-fail: false` for the drill.
- [ ] **Step 3: Verify:** the PM's hidden check, in a temp home: `summonr compile` exits 0; describe reports `execution_class: deterministic_with_io` and no model sites; the drill passes; a familiar allowed only `repo-status` gets "not found" for `herd-verify`.

### Task C1: Measured quality in `describe_ritual` (Sol; Gemini if Sol stops)

**Files:**
- Modify: `src/core.rs:2740`, only the `"baseline"` value of the describe JSON
- Test: `src/core/assay_tests.rs`

**Interfaces:**
- Produces: `describe.baseline = {accuracy, accuracy_interval_95, abstention_rate, cases, mean_ms, tokens, mode, recorded}` or `null`. `mode` is `"simulated"` or `"live"`; `recorded` is epoch ms. These field names come from the existing assay account (`src/core/assays.rs:160-166`).

- [ ] **Step 1: Failing test** `describe_shows_baseline_measurements`: record a baseline with `mock/keyword` on the inbox fixture. Assert that every key above is present, `mode == "simulated"`, `accuracy_interval_95` has length 2, and a ritual without a baseline still gives `null`.
- [ ] **Step 2:** Implement by reading the stored baseline row; add no new storage.
- [ ] **Step 3: Verify** `cargo test describe_shows_baseline_measurements` and `cargo test mcp::` pass, and clippy is clean. The PM runs the full `cargo test`.

### Task D1: Grammar-facts benchmark loop (PM; superseded by D4 after pi was retired)

**Files:**
- Modify: `~/Work/summonr-lab-data/generators/{make_batch.py,score_batch.py}`
- Create: `~/Work/summonr-lab-data/generators/run_loop.sh`

**Interfaces:**
- Consumes: `cases/grammar-facts.jsonl` (generator v2) and `herd export`.
- Produces: `runs/grammar-facts.jsonl` rows `{batch, agent, model, generator_version, source_sha256, correct, total, cases[]}`.

- [ ] **Step 1:** `make_batch.py` writes `source_sha256` into the batch. `score_batch.py` refuses to score when the current `src/grammar.rs` hash differs, takes the last of any duplicate `Qn:` lines, and records `duplicates: [n]`.
- [ ] **Step 2:** `run_loop.sh N`: for each batch, make it (fresh seed), herd post and assign to `local-worker`, watch, take the answer from `herd export`, score it.
- [ ] **Step 3: Verify:** 5 batches run; `runs/` gains 5 rows; per-family accuracy is printed.

### Task D2: Help-examples case family (Gemini)

**Files:**
- Create: `~/Work/summonr-lab-data/generators/help_examples.py`, `cases/help-examples.jsonl`

**Interfaces:**
- Produces: cases `{id, family: "help-valid" | "help-mutant", question, answer: "valid" | "invalid", command, mutation, source_sha256, generator_version}`. Labels are computed by running the real parser against an isolated home: exit 2 means invalid; any other code means it parsed.

- [ ] **Step 1:** Extract every example from `summonr help --json` (or from `src/cli/help.rs` if there's no JSON form), and make mutants of each: drop a required argument, swap a keyword for its flag spelling halfway through, add an unknown clause, repeat a clause.
- [ ] **Step 2:** Label each case by running it under `SUMMONR_HOME=$(mktemp -d)`, and run `summonr core stop` afterwards.
- [ ] **Step 3: Verify:** the PM's check re-runs 20 sampled labels, asserts at least 150 cases with both labels present, and asserts no core socket is left in the temp homes.

### Task D3: More bughunt gold sets (Gemini)

**Files:**
- Create: `examples/10-bughunt/benchmark/fix-*.json` (new files only)

**Interfaces:**
- Consumes: `examples/10-bughunt/benchmark/make_gold.py` exactly as it exists.

- [ ] **Step 1:** Find fix commits in Summonr's history that have no gold set yet: subject `fix` or a test added alongside a source change.
- [ ] **Step 2:** Generate gold sets with `make_gold.py`. Do not edit existing gold files.
- [ ] **Step 3: Verify:** the PM checks that every new file loads, that its snippets occur in the parent commit's source, and that no existing file changed. Target: 10 new sets.

### Task D4: Summonr-native assay of local models (PM; Gemma via llama-server)

**Files:**
- Create: `~/Work/summonr-lab-data/assays/{answer-from-source.yaml,grammar-facts.assay.yaml}`

- [ ] **Step 1:** A ritual that answers a question from supplied source text, with one model step and `abstain` allowed. An assay set built from the grammar-facts cases, with the needed text passed in the inputs.
- [ ] **Step 2:** Record baselines in a temp home with `mock/keyword` (proves the setup), then with each reachable local model.
- [ ] **Step 3: Verify:** `describe_ritual` shows the C1 fields. Model endpoint: provider `gemma: {kind: openai, url: http://127.0.0.1:18482, api_key_env: GEMMA_API_KEY}` in the temp home's config. The key is read from the unit's key file into the environment and never written to data, logs or the plan.

### Task E1: Gap report (PM)

**Files:**
- Create: `docs/superpowers/specs/2026-12-04-agent-gaps.md`

- [ ] **Step 1:** Write up the gaps with evidence:
  - per-caller holds (the same ritual held for agents but not for the owner)
  - logging of agents' rejected commands as grammar cases
  - live-condition previews ("would refuse because…")
  - `output_schema` on the repository rituals
  - AGENTS.md refers to a README "Not built yet" table that no longer exists
  - the 3-second client timeout against the 600-second approved write
- [ ] **Step 2:** The user decides what to build. Nothing in this report is implemented without that decision.

## Order and parallelism

Round 1: A1 (user), B1 (Gemini), C1 (Sol), D4 (PM), E1 (PM).
Round 2: D2 (Gemini), then D3 (Gemini); D4 once C1 is verified and a model is reachable.

## PM stop conditions (pause and report to the user)

- Any step that needs a grant, a familiar, a config change on the real core, or a commit in Summonr.
- A task rejected twice by its check.
- An agent editing outside its owned files in a shared Summonr file.
- Sol stops at its limit: notify the user and reassign.

## Status, 2026-12-04 (PM)

| Task | State | Evidence |
| --- | --- | --- |
| A1 | Done by the owner; verified with `familiar list` and both agents' MCP lists | codex and gemini allowed `repo-status` only |
| B1 | Verified (after a voided PM check error) | herd `b1-herd-verify`; `examples/11-herd/` |
| C1 | Verified | herd `c1-describe-quality`; describe shows baselines on the lab core |
| D1 | Superseded by D4 (pi retired) | `runs/grammar-facts.jsonl` gf-001 |
| D2 | Rejected (sandbox labels 11% wrong); relabeled by PM outside the sandbox; check passes | `cases/help-examples.jsonl` |
| D3 | Verified: 10 new gold sets | herd `d3-gold-sets`; `examples/10-bughunt/benchmark/suite.json` |
| D4 | Done: grammar 87.6% to 100% with code normalization; command validity 85.8% | lab-data `runs/`, README |
| E1 | Written; 11 items for the owner | `docs/superpowers/specs/2026-12-04-agent-gaps.md` |
