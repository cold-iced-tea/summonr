# Summary

[Introduction](introduction.md)

# Start

- [What Summonr is](start/what-summonr-is.md)
- [Install and `summonr demo`](start/install.md)
- [The words](start/words.md)
- [For agents](start/for-agents.md)

# Tutorial: build your vizier

- [Overview](tutorial/index.md)
  - [1. A ritual with no model](tutorial/01-first-ritual.md)
  - [2. Asking a model](tutorial/02-asking-a-model.md)
  - [3. Mana](tutorial/03-mana.md)
  - [4. Grants](tutorial/04-grants.md)
  - [5. Petitions](tutorial/05-petitions.md)
  - [6. Receipts and records](tutorial/06-receipts.md)
  - [7. Testing](tutorial/07-testing.md)
  - [8. Composition](tutorial/08-composition.md)
  - [9. Familiars](tutorial/09-familiars.md)

# The language

- [Ritual format](language/ritual-format.md)
- [Types](language/types.md)
- [Expressions](language/expressions.md)
- [Templates](language/templates.md)
- [The `data` standard library](language/data.md)
- [Schemas](language/schemas.md)
- [Outcomes and exit codes](language/outcomes.md)

# Reagents

- [`file`](reagents/file.md)
- [`http`](reagents/http.md)
- [`git`](reagents/git.md)
- [`gh`](reagents/gh.md)
- [`mail`](reagents/mail.md)
- [`cmd`](reagents/cmd.md)
- [`sight`](reagents/sight.md)
- [`trial`](reagents/trial.md)
- [MCP reagents](reagents/mcp.md)
- [WebAssembly (`wasm`) reagents](reagents/wasm.md)

# The runtime

- [The core and its files](runtime/core.md)
- [Configuration and providers](runtime/config.md)
- [Attune](runtime/attune.md)
- [Live sessions](runtime/sessions.md)
- [Shared jobs](runtime/jobs.md)
- [Rites](runtime/rites.md)
- [Pacts](runtime/pacts.md)
- [Reliquary](runtime/reliquary.md)
- [Workbench, observer, and desktop](runtime/workbench.md)

# Alchemy

- [Drills](alchemy/drills.md)
- [Cassettes (record and replay)](alchemy/cassettes.md)
- [Assays and drift](alchemy/assays.md)
- [Experiments and gleaning](alchemy/experiments.md)

# Governance

- [Authority model](governance/authority.md)
- [Operators and RBAC](governance/rbac.md)
- [Org charters](governance/org-charters.md)
- [Audit log and evidence](governance/audit-and-evidence.md)
- [What Summonr does not claim](governance/limits.md)

# CLI and MCP reference

- [CLI reference](cli-mcp/cli.md)
- [MCP reference](cli-mcp/mcp.md)

# Contributing

- [Architecture, source map, and tests](contributing/architecture.md)

# Part I — Foundations (Easy to Learn)

- [Installation & core lifecycle](getting-started/installation.md)
- [Your first ritual](getting-started/first-ritual.md)
- [Finding your way](getting-started/orientation.md)
- [Glossary](getting-started/glossary.md)

# Part II — Learning by Example

- [The tutorial arc](examples/index.md)
  - [1. Pure code and validation (no model)](examples/01-no-model.md)
  - [2. Adding one bounded judgment](examples/02-first-judgment.md)
  - [3. Model reads, code computes](examples/03-model-reads-code-adds.md)
  - [4. Call a model only for ambiguous forms](examples/04-only-when-needed.md)
  - [5. Batches, parallelism, and recovery](examples/05-batches-and-budgets.md)
  - [6. Handing a ritual to your agent](examples/06-agents.md)
  - [7. Measuring quality with assays](examples/07-assays.md)
  - [8. What to build next](examples/08-ideas.md)

# Part III — Mastering the Architecture

- [Deterministic work, deliberate inference](concepts/determinism.md)
- [Language & compiler](concepts/rituals.md)
  - [Tutorial: Composing a ritual](guides/composing-rituals.md)
  - [Tutorial: Live summons & bindings](guides/live-sessions.md)
  - [Tutorial: Research & model evaluation](guides/research-workflows.md)
  - [Writing clean rituals](guides/writing-rituals.md)
  - [Validating before inference](guides/validation.md)
  - [Python authoring and strict JSON](guides/python-authoring.md)
- [Runtime, authority & budgets](concepts/core.md)
  - [Authority and capability narrowing](concepts/authority.md)
  - [Mana: limits and atomic reservations](concepts/mana.md)
  - [Durability, checkpoints, and `revive`](concepts/reliability.md)
  - [Safe building: cassettes, simulation, drills](guides/safe-building.md)
- [Operations, UI & evaluation](guides/workbench.md)
  - [Watching runs (`scry`)](guides/observer.md)
  - [Developing and testing](guides/development.md)
  - [Provider attunement and probes](attune.md)
  - [Assays, touchstones, and drift](concepts/assays.md)
  - [Efficiency and delegation evidence](concepts/evaluation.md)
  - [Calling rituals from another agent (MCP)](guides/agents.md)
  - [Shared jobs and workers](guides/shared-jobs.md)
  - [Repositories: `git`, `gh`, and `trial`](guides/repositories.md)
- [Cryptographic evidence & cross-party pacts](concepts/evidence.md)
  - [Identity: keys, familiars, and peers](concepts/identity.md)
  - [Organizations: the signed org tree](concepts/organizations.md)
  - [Epitaphs, petition seals, and witnesses](concepts/epitaphs.md)
  - [Pacts: agent-to-agent contracts](concepts/pacts.md)
  - [Running pacts across three devices](guides/pacts-three-devices.md)
  - [Reliquary: signed ritual packs](concepts/reliquary.md)
  - [Rites: multi-stage workflows](concepts/rites.md)

# Part IV — Governance & Audit Evidence

- [Governance & Audit Evidence](governance/index.md)
  - [Deterministic Boundaries & Redaction](governance/deterministic-boundaries.md)
  - [Access Control & Least Privilege](governance/access-control.md)
  - [Tamper-Evident Audit Trails](governance/audit-trails.md)

# Part V — Reference & Horizon

- [Runtime capabilities](reference/capabilities.md)
- [Ritual file format](reference/ritual-format.md)
- [References and conditions](reference/expressions.md)
- [Commands and clauses](reference/cli.md)
- [The standard library](reference/standard-library.md)
- [Pure `data` operations](reference/data.md)
- [Scoped file operations](reference/file.md)
- [The `sight` reagent](reference/sight.md)
- [Scoped HTTP operations](reference/http.md)
- [The `mail` reagent](reference/mail.md)
- [The `git`, `gh`, and `trial` reagents](reference/git.md)
- [MCP-backed stdio reagents](reference/mcp-reagents.md)
- [Configuration and files](reference/config.md)
- [Outcomes and exit codes](reference/outcomes.md)

---

- [Working with bounded intelligence (directions)](directions/index.md)
  - [Live summons and persistent beings](directions/live-summons.md)
  - [Directors and contracted work](directions/directors.md)
  - [Research, harvesting, and laboratories](directions/laboratories.md)
  - [Worlds and perspectives](directions/worlds.md)
- [Proofs and cross-party contracts](planned-features.md)
- [Implementation status (`not-built-yet`)](not-built-yet.md)
