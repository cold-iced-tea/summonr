# Docs rewrite: README and book

Status: approved direction, Kash, 2026-12-05. The decisions and quotes are in cold-iced-tea/summonr-team #34.

## What the docs must say

Summonr is a language and runtime for processes that use LLMs. You write exactly what happens: which parts are code, which are a model's judgment, and what each may touch and spend. Summonr guarantees it runs that way and records that it did. The headline is "Write exactly what your AI processes do. Summonr makes sure that's all they do."

The reader is a deliberate builder who wants precise processes, not auto-approve. The book teaches the way a programming-language book does. The tutorial ends with the reader naming their own resident familiar, the vizier. After the tutorial comes trust escalation: start bounded, then widen with evidence.

## Rules for every page

1. Define every Summonr word at its first use on the page, with a plain gloss, e.g. "mana (the most a run may spend)". The glossary is the backstop, not the definition.
2. No sentence that says nothing. Each sentence either states a fact the reader can use or gives an instruction.
3. Run every command and example against the code on a clean `SUMMONR_HOME` before it goes in. Copy outputs; don't invent them.
4. Never describe something that isn't built as if it were. Unbuilt material goes in clearly marked "Not built yet" boxes that link to `not-built-yet.md`.
5. Write `mana` for today's `essence` from the start (the rename lands before release). Keep a list of every place that has to be re-checked once the rename lands.
6. Keep internal file paths, line numbers and implementation details out of user pages. They belong in a contributor section.

## Outline

- **Start:**
  - What Summonr is (who it's for, trust escalation)
  - Install and `summonr demo`
  - The words: a glossary with plain glosses
- **Tutorial: build your vizier.** Each chapter adds one ability and teaches one idea:
  1. A ritual with no model (inputs, steps, pure data, return; compile and rehearse)
  2. Asking a model (model steps, schemas, abstaining, providers)
  3. Mana (limits, `exhausted`)
  4. Grants (reagents, scopes, `allow`, `--confirm`)
  5. Petitions (`hold`, permit, stale)
  6. Receipts and records (epitaph, `verify`, elegy, ledger)
  7. Testing (drills, record and replay, assays)
  8. Composition (child rituals, `each`, `if`, fallbacks)
  9. Familiars (identity, MCP, proposals)
  10. Your vizier: name it, give it a charter and a morning-brief ritual. Parts that need triggers or the familiar host are marked "next".
- **After the tutorial:** trust escalation, plus cantrips and the mana pool (marked "next").
- **The language (reference):**
  - ritual format
  - types
  - expressions
  - templates
  - data standard library
  - schemas
  - outcomes and exit codes
- **Reagents (reference):** file, http, git, gh, mail, cmd, sight, trial, MCP and wasm reagents.
- **The runtime:**
  - the core and its files
  - configuration and providers
  - attune
  - live sessions
  - shared jobs
  - rites
  - pacts
  - reliquary
  - workbench, observer and desktop
- **Alchemy (test, record, compare):** drills, cassettes, assays and drift, experiments.
- **Governance:**
  - authority model
  - operators and RBAC
  - org charters
  - audit log and evidence
  - what Summonr does not claim
- **CLI and MCP reference:** both spellings, the JSON envelope, exit codes, MCP tools.
- **Not built yet.**
- **Contributing:** architecture, source map, tests.

## Order

1. README.
2. Start.
3. Tutorial chapters 1–9.
4. Language and reagent reference.
5. Runtime.
6. Alchemy.
7. Governance.
8. CLI and MCP reference.
9. Chapter 10 and "after the tutorial".

Existing pages are source material. Each new page lists the old pages it replaces, and an old page is removed only once everything true in it has a new home.
