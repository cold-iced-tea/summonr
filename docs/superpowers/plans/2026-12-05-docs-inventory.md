# Docs Rewrite Inventory (2026-12-05)

Maps all 69 existing pages in `book/src/` (68 in `SUMMARY.md` plus `roadmap.md`) to their target homes in the new outline (`docs/superpowers/specs/2026-12-05-docs-rewrite-design.md`), and lists every claim in the existing pages that could not be verified against the current code (kept as a checklist; old pages are not edited here).

## 1. Page-by-page mapping (69 pages)

### Start
| Existing page | Target in new outline | Notes |
| --- | --- | --- |
| `introduction.md` | `start/what-summonr-is.md` | Replaced by new Start overview (headline, audience, trust escalation). |
| `getting-started/orientation.md` | `start/what-summonr-is.md` | Fold navigation/mental map into Start; drop redundant wrapper once Start + Tutorial land. |
| `getting-started/installation.md` | `start/install.md` | Replaced by Start install + real `summonr demo` walkthrough. |
| `getting-started/glossary.md` | `start/words.md` | Replaced by plain-gloss glossary with `mana` and unbuilt terms marked. |

### Tutorial: build your vizier (Chapters 1–10) & After the tutorial
| Existing page | Target in new outline | Notes |
| --- | --- | --- |
| `examples/index.md` | Tutorial intro / Chapter 1 | Replaced by the unified vizier tutorial arc. |
| `examples/01-no-model.md` | Tutorial Ch. 1 (A ritual with no model) | Source material for inputs, steps, pure data, return, compile, rehearse. |
| `examples/02-first-judgment.md` | Tutorial Ch. 2 (Asking a model) | Source material for model steps, schemas, abstaining, providers. |
| `examples/03-model-reads-code-adds.md` | Tutorial Ch. 2 / Ch. 8 | Deterministic arithmetic after model extraction. |
| `examples/04-only-when-needed.md` | Tutorial Ch. 8 (Composition: `if`) & Ch. 7 (drills) | Conditional model invocation and drills. |
| `examples/05-batches-and-budgets.md` | Tutorial Ch. 3 (Mana) & Ch. 8 (`each`, recovery) | Splits mana limits into Ch. 3 and batch composition into Ch. 8. |
| `getting-started/first-ritual.md` | Tutorial Ch. 4 (Grants) & Ch. 5 (Petitions) | Fixture mailbox grants, `hold`, permit, verify. |
| `examples/06-agents.md` | Tutorial Ch. 9 (Familiars) | Familiar identity, MCP exposure, proposals. |
| `examples/07-assays.md` | Tutorial Ch. 7 (Testing) | Assays, baselines, drift. |
| `examples/08-ideas.md` | Tutorial Ch. 10 (Your vizier) & After the tutorial | Replaced by capstone vizier + trust escalation. |
| `guides/composing-rituals.md` | Tutorial Ch. 8 (Composition) | Child rituals, `each`, `if`, fallbacks. |
| `guides/writing-rituals.md` | Tutorial Ch. 1–8 / Language reference | Split teaching into Tutorial, rules into Language reference. |
| `guides/validation.md` | Tutorial Ch. 1 & Language reference | Offline compile + rehearsal before inference. |
| `guides/python-authoring.md` | Language reference (`ritual-format.md`) or Alchemy | JSON front-end and strict authoring boundary. |

### The language (reference) — **rewritten in `book/src/language/` (Task 5)**
| Existing page | Target in new outline | Status / Notes |
| --- | --- | --- |
| `concepts/rituals.md` | `language/ritual-format.md`, `language/types.md` | **Replaced** (Task 5). |
| `concepts/determinism.md` | `start/what-summonr-is.md`, `language/data.md` | **Replaced** (Tasks 1 & 5). |
| `reference/ritual-format.md` | `language/ritual-format.md`, `language/schemas.md` | **Replaced** (Task 5); covers `mana`/`essence`, `hold` taint check, `unbound`, `requests: 0` compile check. |
| `reference/expressions.md` | `language/expressions.md`, `language/templates.md` | **Replaced** (Task 5); split into dedicated Expressions and Templates pages. |
| `reference/data.md` | `language/data.md` | **Replaced** (Task 5); all 45 pure `data.*` ops verified by `scripts/check_reference_ops.py`. |
| `reference/standard-library.md` | `language/data.md`, `reagents/*.md` | **Replaced** (Task 5). |
| `reference/outcomes.md` | `language/outcomes.md` | **Replaced** (Task 5); includes `drifted` (exit 12). |
| `concepts/essence.md` | `tutorial/03-mana.md`, `language/ritual-format.md` | Partially replaced (Ch. 3 + Language); runtime accounting stays for Runtime pass. |

### Reagents (reference) — **rewritten in `book/src/reagents/` (Task 5)**
| Existing page | Target in new outline | Status / Notes |
| --- | --- | --- |
| `reference/file.md` | `reagents/file.md` | **Replaced** (Task 5); 8 ops verified by `scripts/check_reference_ops.py`. |
| `reference/http.md` | `reagents/http.md` | **Replaced** (Task 5); 6 ops verified by `scripts/check_reference_ops.py`. |
| `reference/git.md` | `reagents/git.md`, `reagents/gh.md`, `reagents/trial.md` | **Replaced** (Task 5); 19 git + 4 gh + 1 trial (`exec`) ops verified by `scripts/check_reference_ops.py`. |
| `guides/repositories.md` | `reagents/git.md`, `reagents/gh.md`, `reagents/trial.md`, `reagents/cmd.md` | Reference tables **replaced** (Task 5); walkthroughs remain for Runtime/Guides pass. |
| `reference/mail.md` | `reagents/mail.md` | **Replaced** (Task 5); 4 ops verified by `scripts/check_reference_ops.py`. |
| `reference/sight.md` | `reagents/sight.md` | **Replaced** (Task 5); 1 op verified by `scripts/check_reference_ops.py`. |
| `reference/mcp-reagents.md` | `reagents/mcp.md` | **Replaced** (Task 5). |
| *(missing dedicated page)* | `reagents/cmd.md`, `reagents/wasm.md` | **Added** (Task 5); 3 cmd ops verified by `scripts/check_reference_ops.py`, plus WASI `wasm` reagent reference. |

### The runtime
| Existing page | Target in new outline | Notes |
| --- | --- | --- |
| `concepts/core.md` | Runtime: the core and its files | Core daemon lifecycle, socket, SQLite store. |
| `concepts/reliability.md` | Runtime: the core and its files | Durability, checkpoints, `revive`, `recast`, `finally`. |
| `reference/config.md` | Runtime: configuration and providers | `config.yaml`, providers, command backends, paths. |
| `attune.md` | Runtime: attune | Provider attunement and probes. |
| `guides/live-sessions.md` | Runtime: live sessions | `summon`/`session`, `soul`, `bind`, `imbue`, `bid`, `lethe`, `inscribe --session`. |
| `guides/shared-jobs.md` | Runtime: shared jobs | Worker pools and job claims. |
| `concepts/rites.md` | Runtime: rites | Multi-stage workflows with gates and assumptions. |
| `concepts/pacts.md` | Runtime: pacts | Agent-to-agent contracts. |
| `guides/pacts-three-devices.md` | Runtime: pacts | Worked multi-device pact walkthrough. |
| `concepts/reliquary.md` | Runtime: reliquary | Signed ritual packs. |
| `guides/workbench.md` | Runtime: workbench, observer and desktop | Command workbench TUI. |
| `guides/observer.md` | Runtime: workbench, observer and desktop | `scry` / `daemon` observer TUI. |

### Alchemy (test, record, compare)
| Existing page | Target in new outline | Notes |
| --- | --- | --- |
| `guides/safe-building.md` | Alchemy: drills & cassettes | Record, replay (`--strict`), simulate, drills. |
| `concepts/assays.md` | Alchemy: assays and drift | Assays, touchstones, baselines, drift, gleaning. |
| `concepts/evaluation.md` | Alchemy: experiments | Efficiency and delegation evidence. |
| `guides/research-workflows.md` | Alchemy: experiments | `sweep`, `judge`, `weigh` experiments. |

### Governance
| Existing page | Target in new outline | Notes |
| --- | --- | --- |
| `concepts/authority.md` | Governance: authority model | Standing grants, content-hash binding, `--confirm`, narrowing. |
| `concepts/identity.md` | Governance: operators and RBAC / Runtime | Keys, familiars, peers, `listen`, TLS. |
| `concepts/evidence.md` | Governance: audit log and evidence | Claims vs observed evidence, petitions, elegies. |
| `concepts/epitaphs.md` | Governance: audit log and evidence | Epitaphs, chain marks, witnesses, TSA. |
| `governance/index.md` | Governance: overview | Strip internal `src/` paths to Contributing. |
| `governance/deterministic-boundaries.md` | Governance: authority model / Contributing | Strip internal `src/` paths to Contributing. |
| `governance/access-control.md` | Governance: operators and RBAC | Strip internal `src/` paths to Contributing. |
| `governance/audit-trails.md` | Governance: audit log and evidence | Strip internal `src/` paths to Contributing. |

### CLI and MCP reference
| Existing page | Target in new outline | Notes |
| --- | --- | --- |
| `reference/cli.md` | CLI and MCP reference | Both spellings, JSON envelope, exit codes. |
| `reference/capabilities.md` | CLI and MCP reference / Runtime | Fold into reference pages or keep as a concise index. |
| `guides/agents.md` | CLI and MCP reference (MCP tools) | MCP stdio/HTTP tools, familiar signing, `user_only`. |

### Not built yet & Directions
| Existing page | Target in new outline | Notes |
| --- | --- | --- |
| `not-built-yet.md` | `not-built-yet.md` | Keep as single authoritative list of unbuilt features. |
| `roadmap.md` | `not-built-yet.md` / Contributing | Orphaned from `SUMMARY.md` (only linked from `not-built-yet.md`); consolidate. |
| `planned-features.md` | `not-built-yet.md` | Consolidate unbuilt specs or mark clearly as future directions. |
| `directions/index.md` | After the tutorial / `not-built-yet.md` | Forward-looking directions; keep clearly separated from built behavior. |
| `directions/directors.md` | After the tutorial / `not-built-yet.md` | Future direction (vizier / supervisor concepts). |
| `directions/laboratories.md` | After the tutorial / `not-built-yet.md` | Future direction. |
| `directions/live-summons.md` | Runtime (`live-sessions.md`) / `not-built-yet.md` | Separate built live sessions from unbuilt persistent beings. |
| `directions/worlds.md` | After the tutorial / `not-built-yet.md` | Future direction. |

### Contributing
| Existing page | Target in new outline | Notes |
| --- | --- | --- |
| `guides/development.md` | Contributing: architecture, source map, tests | Source map, testing, design invariants. |

---

## 2. Unverified or stale claims found in existing pages (not fixed yet)

Total unverified/stale claims recorded: **16**.

1. **`getting-started/glossary.md:17`** — Lists reagents as `mail, file, git, data, or an owner-configured stdio MCP server`, omitting `http`, `gh`, `trial`, `cmd`, `sight`, and `wasm` reagents implemented in `src/reagent.rs` / `src/reagents/`.
2. **`getting-started/glossary.md:22`** — Lists `essence` ceilings as `requests, tokens, time, tool_calls, and items`, omitting `cost` (which is implemented in `src/ritual/mod.rs` and `src/util.rs`).
3. **`getting-started/installation.md:52`** — Lists custom provider kinds as `openai | anthropic | ollama`, omitting `kind: command` (implemented in `src/command_backend.rs` and documented in `reference/config.md`).
4. **`reference/cli.md` (Clauses table)** — Omits the `strict` / `--strict` clause for `replaying` / `--replay` (implemented in `src/grammar.rs`).
5. **`reference/cli.md` (Exit codes / verbs)** — Does not list `drifted` (exit 12) in the `run` / `invoke` verb summary or `strict` in the `replaying` description.
6. **`reference/outcomes.md:65–66`** — References removing `invalid_invocation` as "This developer-preview change", a transient migration note rather than a verified current contract fact.
7. **`reference/ritual-format.md`** — Does not yet document the compile-time refusal when `essence.requests: 0` has a reachable model step (`V::check_zero_request_budget` in `src/ritual/validate.rs`) or the compile-time taint check forbidding `hold:` from depending on model output (`src/ritual/validate.rs`).
8. **`reference/ritual-format.md`** — Does not document `unbound: true` for held operations without a resource digest binding (implemented in fix-first A3).
9. **`reference/capabilities.md:22`** — Still describes `invoke ... recording PATH` without mentioning `cassette_version: 2`, failed-attempt recording, unused-entry warnings, or `replay --strict` (exit 12).
10. **`governance/deterministic-boundaries.md:22,26`** — Names tool operations `file.read` and `file.write`; the actual built-in tool names in `src/reagents/file_reagent.rs` are `file.read_text` and `file.write_text`.
11. **`governance/access-control.md:34`** — Claims "Only `reagent` permissions are enforced"; needs re-verification against `src/core/rbac.rs` and `src/core/operators.rs` (including RPC role enforcement and upcoming org-tree checks).
12. **`governance/index.md`, `governance/access-control.md`, `governance/audit-trails.md`, `governance/deterministic-boundaries.md`** — Embed internal source paths (`src/core/audit.rs`, `src/exec.rs`, `src/reagent.rs`, SQLite table/trigger names) on user-facing pages (violates design Rule 6; those implementation details belong in Contributing).
13. **`guides/safe-building.md:9`** — Claims "All of these are command-line features. The MCP server offers none of them." In reality, `src/mcp.rs` exposes `simulate_ritual`, `record_ritual`, `replay_ritual`, and `drill_ritual`.
14. **`guides/observer.md` and `guides/workbench.md`** — Terminal screenshots/transcripts and keybinding tables were not re-run against the current binary in this pass; must be re-verified when rewriting the Runtime section.
15. **`examples/01-no-model.md` through `examples/07-assays.md` and `getting-started/first-ritual.md`** — Command outputs, token counts, and `summonr` CLI examples were not re-executed in this pass; must be re-run on clean temp `SUMMONR_HOME` when writing Tutorial Chapters 1–9.
16. **`directions/*.md`, `planned-features.md`, `roadmap.md`** — Several items described as planned/roadmap (e.g., `cmd`, `sight`, `pacts`, `rites`, `reliquary`, `attune`, `live sessions`) are now built, while others (e.g., `vizier`, `cantrips`, `mana pool`, triggers, familiar host) are not yet built; these pages need full reconciliation against `not-built-yet.md`.
