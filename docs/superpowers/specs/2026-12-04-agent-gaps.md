# What agents still lack in Summonr: gap report

Task E1 of `docs/superpowers/plans/2026-12-04-agents-as-customers.md`. Written 2026-12-04 by launch-review
(Claude), from using Summonr as a familiar over MCP and from coordinating four agents in Herdr. Status notes
record changes made since the report. Each gap records an owner decision and includes proposed wording for
`book/src/not-built-yet.md` where applicable.

## 1. Holds depend on the ritual, not the caller

**Evidence:** familiar `claude` is allowed `commit-work`; `preview_ritual` reports `missing_permissions: []`, and
its `git.commit` write is not held. The only per-run hold control is a ritual input marked `user_only`
(README, "Owner-locked controls"), and it is the same for every caller. An agent's "no commits unless asked"
rule held only because the agent followed it.

**Gap:** no way to say "this ritual runs directly for the owner and is held for familiars", or "held for
`codex`, direct for `claude`".

**Proposal:** a per-familiar allow flag, `familiar allow NAME RITUAL held` (`--held`), that makes every write by
that familiar's runs of the ritual a petition. Enforced in `src/reagent.rs` beside the grant check, never in a
prompt. New clause, so it needs keyword and flag spellings with a paired test in `src/grammar.rs`.

**not-built-yet row:** `Per-caller holds | A ritual's writes are held or not for every caller alike; a familiar
cannot be made to petition where the owner would not.`

## 2. Previews cannot say a run would be refused

**Evidence:** `preview_ritual commit-work` lists its effects but leaves the worktree check (`data.assert`
on `git.worktree_for`) unresolved ("live tool results stay unresolved"). An agent only learns at run time.

**Proposal:** a preview mode that performs a ritual's *read* effects only (never writes or model calls) and
evaluates the `data.assert` steps that depend on them, reporting "would refuse: STEP: MESSAGE". It runs
deterministic reads the owner has already granted, so it adds no authority.

## 3. Agents' rejected commands are lost

**Evidence:** in one session an agent wrote three invalid commands from the keyword language (`session ask`,
`within` on `summon`, `--timeout` as a session budget). Each was rejected with exit 2, and nothing kept them.

**Proposal:** record rejected parses (the argv and the error, from callers that opt in or from familiars)
in a local log that `glean` can read. Every rejection is a labeled grammar case, invalid by construction.
Measure which spellings agents get wrong; fix the help or the grammar where they cluster.

## 4. Repository rituals declare no output schema

**Evidence:** `describe_ritual repo-status` returns `output_schema: null` and `return_types: {repos: "list of object"}`.

**Proposal:** add `output_schema` to the six `rituals/repo/` rituals. This needs no Rust, only YAML and
drills, and it lets an agent check a result before chaining it.

## 5. Measured quality is partial in `describe_ritual`

**Evidence:** the baseline shows `{accuracy, cases}` only (`src/core.rs`, contract). **In progress:** Task C1 adds
the interval, abstention rate, mean time, tokens, mode and recorded time.

**Next (not in C1):** show the most recent drift verdict and its date, so an agent can tell a stale baseline
from a current one.

## 6. Desktop client: 3-second socket timeout

**Evidence:** `desktop/src/client.rs:49` sets 3 s read and write timeouts on every core call. Approved writes may
take up to 600 s (`APPROVED_WRITE_TIME`), so a permit that is still applying reads as a failure in the desktop.
The review window treats that as indeterminate and re-checks (Phase::Checking), so it is safe, but noisy.

**Proposal:** a per-call timeout, longer for `petition_decide`.

## 7. One error code for bad syntax and bad input

**Status:** Built in the developer preview. Both codes use exit 2. The old
`invalid_invocation` code has no compatibility alias.

**Evidence:** labeling 256 help-example cases (lab data `cases/help-examples.jsonl`), an unknown flag, a repeated
`--json`, a stray positional and a missing ritual name all returned `invalid_invocation`. A well-formed command
whose input file was absent returned the same code with an `input form: ./form.txt: cannot read` message.

**Proposal:** split the code: `invalid_syntax` (the parser refused the argv; carries the argument index) vs
`invalid_input` (the ritual refused a value), both still exit 2. An agent can then retry differently: fix its
command, or fix its data. Datasets get clean labels without matching English text.

## 8. `compile` accepts a literal path that can never work

**Evidence:** a lab ritual used `data.get` with `path: "0"`. `summonr compile` returned ok. Every one of 210 assay
cases then failed at run time with `invalid output: path must be an empty or slash-prefixed JSON pointer`, after
paying for the model call each time (695k tokens).

**Proposal:** validate literal `path` arguments of `data.get` (and other pointer-taking operations) at compile
time. Only interpolated paths need a runtime check. Same idea for any literal argument whose schema is known
statically: if it would fail on every run, refuse it before the first one.

## 9. A clause keyword in the target position is read as a name

**Evidence:** labeling help-example mutants with the real CLI: `invoke given count=10 …` (ritual name dropped)
answers `not_found: no ritual given in the grimoire`, and `… reading form=…` answers `no ritual reading`. The
parser accepted a clause keyword as the ritual name; only the core's lookup failed. A model judging the same
command said "a ritual name is required", which is the reading AGENTS.md asks for ("ambiguous references are
errors, never guesses").

**Proposal:** refuse a target that equals a clause keyword (exit 2, `expected a ritual name, found the clause
given`), and refuse ritual, familiar and session names equal to clause keywords at inscribe and creation time,
so the ambiguity cannot arise.

## 10. `--help` silently accepts unknown words after it

**Evidence:** `summonr run --help --help-cases-unknown`, `run --help --help` and `run --help extra` all exit 0.

**Proposal:** either document that `--help` ends parsing, or apply the normal unknown-flag and repeated-clause
errors to the rest of the line. Low priority; noted because agents learn the grammar from what it accepts.

## 11. Documentation drift

**Evidence:** `AGENTS.md` tells agents to report gaps "against `README.md`'s 'Not built yet' table". That table is
`book/src/not-built-yet.md`; README has no such section.

**Proposal:** fix the pointer in `AGENTS.md`. (One line; owner's file.)

## 12. An assay cannot expect a refusal

**Evidence:**
- `receipt-total` is designed to refuse a receipt whose lines do not add up to the printed subtotal.
- In an assay, a refused run counts as wrong. Only `returned`, or `abstained` with a matching `expect`, can be
  correct (`book/src/concepts/assays.md`).
- So the ritual's most important behaviour, refusing doctored input, cannot be measured with Summonr's own tool.
  The lab scored 20 doctored receipts with a script that ran each one instead
  (`summonr-lab-data/generators/score_refusals.py`).

**Proposal:** an expected outcome in a case, `expect: {outcome: failed}` or `{outcome: invalid}`, optionally with
a message substring. Such a case is correct only when the run ends that way. Drills already have
`expect.outcome`, so this brings assays in line with them.

## 13. Backend-specific settings make `--model` a trap

**Evidence:**
- `bughunt-scan-file` pins `settings: {num_ctx: 16384, num_predict: 4096}` for Ollama.
- Run with `--model gemma/local-worker`, an OpenAI-compatible provider, every model call failed with ``setting
  `num_ctx` is not supported by the openai backend``. The bench made **825 failing requests in 28 s**, each
  charged to essence, before reporting "is the model or backend available?".
- Both the model and the settings are known when the run is accepted.

**Proposal:**
- Check the settings against the resolved backend at acceptance, once, and refuse the run with exit 2 naming the
  setting.
- Separately, decide whether `num_ctx` should be dropped silently for backends that size their own context. I
  would refuse it, per "nothing inferred", and document the per-backend setting names next to `--model`.

## 14. Extra positional words are silently ignored (`stop A B` stops only A)

**Evidence:** Found by the lab's command judge.
- Gemma, given only `stop`'s help section, called `summonr stop s-1234 help-cases-extra` invalid: the usage is
  `stop SUMMON|--all`. The real parser accepts the command.
- `src/main.rs:884` reads `target(&op, …)`, which is the first positional only, and drops the rest.
  `summonr stop s-1 s-2` therefore stops `s-1` and says nothing about `s-2`.
- `rituals read NAME EXTRA` (`src/main.rs:666`) ignores `EXTRA` the same way.
- `petition permit ID…` takes several IDs by design, so it is correct.

**Why it matters:** AGENTS.md says unknown inputs are errors, never guesses. An agent or a person stopping two runs
believes both stopped.

**Proposal:**
- Declare each command's positional arity in `src/grammar.rs`, next to `VERBS`.
- Refuse surplus words with exit 2: `unexpected word \`s-2\`: stop takes one summon; stop each, or use --all`.
- Add a paired test per command.

The judge's other remaining "misses" are this gap and gaps 9 and 10, where the parser is more lenient than its
usage text.

## 15. No decimal arithmetic in `data`

**Evidence:**
- `data.arithmetic` and `data.sum_integers` take signed 64-bit integers only (`book/src/reference/data.md`).
- The TAT-QA benchmark (financial-report questions) needs results like `(1,496.5 - 1,202.9) / 1,202.9 * 100`.
- The lab had to run an owner-defined calculator command (`tatqa-calc`: a Python `Decimal` evaluator with a
  numbers-and-operators whitelist) through `cmd.read`, for what should be a pure operation.
- Money, ratios and percentages are the everyday business case for "model reads, code computes".

**Proposal:** `data.decimal`:
- inputs: decimal strings `left` and `right`, and an `operator` (`add`, `subtract`, `multiply`, `divide`);
- `places` and `rounding` (`half_up` or `half_even`), required for `divide`;
- exact decimal arithmetic, with results as decimal strings.

Also `data.parse_decimal`, from strings like `$(1,234.50)`, with the convention stated and nothing guessed.
Possibly a bounded `data.expression` over decimal strings, which would remove the command from the benchmark
ritual entirely.

## 16. A config error looks like "core did not answer"

**Evidence:** A `commands:` entry without `cwd` made every CLI call return `backend_unavailable: the core did
not answer`. The reason (`missing field \`cwd\``) was only in `state/core.log`. Two calls racing to start the
core also produced `backend_unavailable` ("another core owns this state directory").

**Proposal:**
- When autostart fails on configuration, return `invalid_config` (exit 2) with the parse error.
- When another core is still starting, wait for its socket, briefly, instead of failing.

## 17. Schemas cannot say "or null"

Found while giving `rituals/repo/*` output schemas (gap 4). Reagents return nullable fields (`git.status.branch`,
`git.worktrees[].clean`, a batch item's `error`), and the type checker models them (`Ty::Nullable`), but the
schema subset refuses `type: [string, "null"]` ("schema type must be a supported single type",
`src/schema.rs`), and has no `anyOf`. The workarounds are all wrong: `{}` is read as a compact field map and
becomes an empty *object* (`src/ritual/inputs.rs`), and leaving the field out forces `additionalProperties: true`.
Separately, the incompatibility error prints both sides the same way ("has type list of object, expected list
of object from output_schema"), so it does not say which field disagrees.

Fix: accept a two-element `type` of one supported type plus `"null"`, check it at run time, map it to
`Ty::Nullable` in `Ty::from_schema`, and name the first differing field path in the incompatibility message.
