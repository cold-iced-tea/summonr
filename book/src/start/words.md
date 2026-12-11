# The words

> *We believe that we invent symbols. The truth is that they invent us; we are their creatures, shaped by their hard, defining edges.*
>
> — Gene Wolfe, *The Shadow of the Torturer*

Short, grep-able names with one meaning per word. Every page in this book defines a term on first use; this page is the complete reference list.

## Core concepts

| Word | Plain gloss |
| --- | --- |
| **ritual** | A versioned procedure written in YAML or strict JSON: inputs, steps, mana limits, required permissions, and return shape. |
| **inscribe** (`save`) | Validate a ritual, embed its bindings, pin child ritual versions, and save it under its content hash. |
| **efface** (`unsave`) | Remove a saved ritual, or one version of it, with its grants. Its past runs stay in history and still verify. |
| **grimoire** (`rituals`) | The local store of inscribed rituals. |
| **reagent** | A scoped capability family: built-in `data`, `lot`, `file`, `http`, `git`, `gh`, `mail`, `cmd`, `sight`, `trial`, and `colab`, plus owner-configured stdio MCP and WebAssembly tools. |
| **satchel** (`tools`) | The inventory of available reagents and their tools. |
| **grant** (`allow`) | Standing permission given by the owner to one ritual (bound to its content hash) for one tool within an explicit scope. |
| **revoke** (`disallow`) | Withdraw a standing grant from a ritual. |
| **mana** | The hard ceiling on what a run may spend: requests, tokens, cost, wall time, tool calls, and loop items. |
| **binding** | A local document embedded and hashed at inscription, supplied verbatim to the model steps that name it. |
| **core** | The background service that owns the database and keys, enforces grants and mana, and executes runs. |

## Execution and approval

| Word | Plain gloss |
| --- | --- |
| **summon** | One bounded execution of a ritual (or child ritual), identified by an ID such as `s-882e0cb1…`. |
| **invoke** (`run`) | Start a summon. |
| **rehearse** | Resolve inputs, print declared effects, mana, and missing grants without running anything (`summonr rehearse`). |
| **abstain** | A model step explicitly declining to decide; its output is withheld, and it blocks downstream writes in its scope without failing the run. |
| **withheld** | What the output of an abstained step is: kept in the run record for the owner, unreadable by any ritual or other caller. A condition that reads it is **unknown**. |
| **petition** (`approval`) | A write step paused for the owner's explicit decision before executing, whether held by a grant's approval floor, the step's `hold:`, or a pact caller hold. |
| **ward** (`approval floor`) | The owner's approval floor on a write grant atom (`warded always \| never` / `--hold always \| never`). Ritual text, revisions, and child rituals can never lower a floor. |
| **permit** / **deny** | Approve or reject a pending petition; permitting re-checks grants and resource digests before running the write. |
| **emend** (`correct`) | Deny a pending petition and record what the model's answer should have been; sealed with the denial and exported as a label. |
| **offering** (`proposal`) | A draft ritual submitted for owner review (`list`, `show`, `accept`, `reject`) before inscription. |
| **verify** (command) | Check this core's epitaph chain, a chain mark, an exported receipt file, or a pact thread (`summonr verify`). |
| **read-back check** (`verify:` step key) | A deterministic read-back after a write step that checks whether external state matches what was expected. |
| **fence** | An external-effect write guard that prevents conflicting concurrent writes across overlapping runs. |
| **unwarded_target** (`open_target`) | A step-level opt-out (`unwarded_target: true` / `open_target: true`) placing a write step's target outside the compile-time ward that normally keeps raw model output off write targets; shown in `preview` and `proposal show`, requires `--confirm` on `allow`, and requires `--targets open` on every covering grant atom. |
| **witness** | A peer core or RFC 3161 Time-Stamping Authority that externally anchors your epitaph chain head against rollback or truncation. |
| **soul** / **bid** / **lethe** / **imbue** | Live session commands: system prompt (`soul`), bounded turn (`bid`/`ask`), trim history (`lethe`/`forget`), and mid-session setting/mana update (`imbue`). |
| **elegy** (`record`) | The complete local record of a finished summon: inputs, model payloads, usage, effects, warnings, and result. |
| **ledger** (`logs`) | The chronological event stream of a summon. |
| **epitaph** (`receipt`) | The signed, hash-chained fingerprint summary of a finished summon or petition decision. |
| **circle** (`list`) | Summons currently running. |
| **graveyard** (`history`) | Summons that have ended. |
| **await** (`wait`) | Block until a summon finishes. |
| **banish** (`stop`) | Signal a running summon to stop while keeping finished checkpoints. |
| **revive** (`resume`) | Resume an `exhausted`, `cancelled`, or `interrupted` root summon from its last durable checkpoint. |
| **recast** | Branch a new summon from an earlier step checkpoint of an ended run (`summonr recast RUN STEP`). |

## Testing, replay, and drift

| Word | Plain gloss |
| --- | --- |
| **drill** (`cases`) | An offline test file that feeds scripted model answers to a ritual and checks outcomes, results, and effect counts. |
| **cassette** | A recorded JSON transcript of a run's model attempts (successes and failures) and non-pure tool calls, used for offline replay. |
| **simulate** (`--simulate`) | Run live reads and model calls while turning writes into recorded proposals without performing them. |
| **assay** (`test`) | Score a ritual against a labeled case set to establish a baseline or detect model/provider drift. |
| **touchstone** | A pure ritual (zero model requests) that computes expected answers for a drill or assay without hand-written labels. |
| **glean** (`sample`) | Sample real finished runs into unlabeled candidate cases for an assay set. |
| **exhume** (`dataset`) | Export ended runs to local JSONL with inputs, model exchanges, usage, outcomes, and review labels (`summonr dataset export`). |
| **sweep** / **judge** / **weigh** | Experiment commands: run a parameter sweep (`experiment`), score trials (`score`), and rank/compare variants (`rank`). |
| **attune** (`probe`) | Probe an OpenAI-compatible or Ollama provider for schema enforcement, seed determinism, and output-cap behavior. |
| **omen** (`advisory`) | A non-blocking warning sign drawn from repository history or topology before a change lands: an untouched file that historically co-mutates with your diff (`scry dom check-diff` / `scripts/arch-check.sh`), signaling potential drift outside the files you edited. |

## Agents, workflows, and federation

| Word | Plain gloss |
| --- | --- |
| **familiar** | A named agent identity with its own Ed25519 key, allowed to call only the rituals, pacts, and provider probes the owner grants it. |
| **possess** (`launch`) | Run an external agent process under a separate OS user as a named familiar with a cleared environment and isolated socket. |
| **summoner** | A human principal in organization mode, linked to the offline root key or a parent summoner by a signed charter. |
| **charter** | A signed, sequenced authority document (`summonr org charter`) linking a summoner or familiar to its parent in the org tree. |
| **rite** (`workflow`) | A multi-stage workflow chaining rituals with review gates and explicit assumptions. |
| **pact** (`contract`) | A signed contract between two Summonr cores pinning a ritual, limits, and caller-held approvals across machines. |
| **reliquary** (`registry`) | A signed, shareable pack of rituals and their pinned child closure. |
| **sight** (`vision`) | Scoped image reading (`sight.read_image`) that passes digest-verified image handles to vision-capable models. |

## The eight schools

The book organizes advanced capabilities into eight schools, each paired with its plain meaning:

| School | Plain meaning |
| --- | --- |
| **Conjuration** | the art of calling helpers (familiars, MCP, sessions, pacts, peers, reliquaries, external MCP/Wasm tools) |
| **Abjuration** | the study of wards (grants, petitions, mana, fences, path/egress/sandbox rules, authority, RBAC, org charters, limits) |
| **Evocation** | the art of calling forth (shared jobs, rites, `listen`, and planned triggers) |
| **Divination** | the art of seeing (desktop, `follow`, `audit`, `chain`, `witness`, `verify`) |
| **Necromancy** | the art of raising the dead (records, logs, history, epitaphs, cassettes/replay, `revive`, `recast`, `glean`, exports) |
| **Alchemy** | the craft of testing and refining (`compile`, `rehearse`, drills, assays, experiments `sweep`/`judge`/`weigh`, `attune`, `trial`) |
| **Enchantment** | the craft of imbuing (example banks, prompt tuning against assays, distillation/LoRA — mostly not built yet) |
| **Transmutation** | the art of change (proposals today; evidence-backed escalation, model-step → code, and cantrips planned next) |

## Not built yet

> **Not built yet:** The terms below are part of the planned language and runtime design, not implemented features. See [What is not built yet](../not-built-yet.md).

| Word | Planned meaning | State |
| --- | --- | --- |
| **cantrip** | A known fix the owner approved after handling an issue once or twice, which a familiar may apply on its own, paid from its mana pool. | Not built yet ([status](../not-built-yet.md)) |
| **mana pool** | A familiar's standing mana allowance that refills on a schedule. | Not built yet ([status](../not-built-yet.md)) |
| **communion** | A unified owner inbox for reviewing summaries, petitions, and proposals from resident familiars. | Not built yet ([status](../not-built-yet.md)) |

## Outcome words

Scripts should match the lowercase outcome key in JSON. The CLI also shows an archaic rubric beside it.

| Outcome | Rubric | Meaning | Exit code |
| --- | --- | --- | --- |
| *(running)* | LABOURS | Still in execution. | — |
| `returned` | AT REST | Finished and returned its value. | 0 |
| `abstained` | KEPT SILENCE | Finished; a top-level model or child ritual step abstained. Returns no data. | 0 |
| `held` | AWAITING LEAVE | Finished with a write waiting for the owner's approval. | 6 |
| `exhausted` | SPENT | Reached a mana ceiling. | 10 |
| `cancelled` | BANISHED | Stopped by `banish` / `stop`. | 11 |
| `invalid` | SPOKE AMISS | A model reply failed to parse or violated its schema, or a `data.*` check (such as `data.assert`) rejected a value. | 11 |
| `failed` | FELL | An external tool step, `if` condition, or authorization check failed. | 11 |
| `unverified` | UNVERIFIED | A completed write failed its read-back `verify` check. | 11 |
| `interrupted` | LOST | The core stopped mid-run; completion could not be established. | 11 |
| `drifted` | DRIFTED | A `replay --strict` run finished with unused recorded entries. | 12 |
