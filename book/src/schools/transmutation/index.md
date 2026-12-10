# Transmutation, the art of change

> *I live my life in widening circles that reach out across the world.*
>
> — Rainer Maria Rilke, *Book of Hours*

Transmutation is how rituals evolve safely over time—from human-reviewed drafts to tighter budgets, fewer manual holds, and eventually turning proven model steps into deterministic code. Every change stays an explicit, owner-approved transition.

## Built today

- **Agent-authored proposals (`propose_ritual` → `summonr proposal`):** a named familiar can draft a new ritual over MCP; the core computes a deterministic static review (`summonr proposal show ID`), and the owner decides `proposal accept` or `proposal reject`. Accepted new-ritual proposals always start with **zero grants** ([Chapter 3: Have your agent write one](../../tutorial/03-your-agent-writes-one.md)).
- **Evidence-backed revision proposals & Model → Code crystallization (Transmutation Phase 1 & 2):** an agent (over MCP `propose_ritual` with `revises_hash` / `revises_version`) or operator/owner (over CLI `summonr proposal submit FILE --revises VERSION` / `summonr offering submit FILE revising VERSION`) can propose a revision `vN → v(N+1)` of an existing saved ritual. `summonr proposal candidates [RITUAL]` (and the read-only `transmutation_candidates` MCP tool) scan authorized rituals for excess `mana` headroom, deterministic model steps ready for crystallization, and clean `hold: true` approval streaks; `summonr proposal tighten RITUAL` auto-drafts a telemetry-backed `mana_tightening` proposal for owner review. The core computes a deterministic structural diff (`crystallization`, `mana_tightening`, or `general_revision`), reports historical resource headroom against past `Returned` runs, and—for pure deterministic candidates (`pure_deterministic`, `mana.requests: 0`)—automatically replays the candidate in sealed offline mode against the base version's assay baseline (including pinned touchstones) and recent `Returned` runs. `summonr proposal show ID` renders the Transmutation Review and proof; `summonr proposal accept ID [--confirm]` (`offering accept ID [confirmed]`) re-verifies base version/hash and contract integrity inside an `IMMEDIATE` transaction, requires `--confirm` for risk-widening changes (new write/exec effects, `open_target: true`, removing `user_only: true`, relaxing step `hold: true`, or unpinned-grant exposure), keeps existing hash-pinned grants pinned to `vN` until confirmed with `summonr allow NAME --confirm`, and preserves all approval floors (`hold: always`).
- **Cantrips (`summonr cantrip` / `summonr helper`, MCP `learn_cantrip` / `list_cantrips` / `cast_cantrip` / `forget_cantrip`):** strictly pure deterministic (`data.*` only, `mana.requests: 0`, zero I/O, zero model calls, zero grants) helpers that a familiar or owner can learn and cast instantly in sealed mode (`Gated::sealed`) without spending grants ("spell slots") or waking the owner for approval. Each familiar's cantrip namespace is strictly isolated.
- **Manual trust escalation:** inspect receipts and assays, edit the ritual to remove `hold: true` or tighten `mana`, re-inscribe with `--replace`, review the structural diff (`summonr allow NAME --confirm`), and confirm the new hash ([After the tutorial: trust escalation](../../after-the-tutorial.md)).

## Next (not built yet)

> *If people reach perfection they vanish, you know.*
>
> — T.H. White, *The Once and Future King*

> **Not built yet:** The features below are planned next and are **not implemented** in today's binary (see [What is not built yet](../../not-built-yet.md)):
> - **Autonomous escalation scheduling:** Summonr proactively generating and queuing revision proposals on its own schedule once run and assay history cross a threshold (today, `summonr proposal candidates` / `proposal tighten` or an agent's `propose_ritual` triggers the workflow explicitly).
