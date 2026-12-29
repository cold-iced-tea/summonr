# Status, Capabilities, and Enforcement Boundaries

This document summarizes what is released, what is on the development branch, what is not built yet, and where Summonr's security boundaries begin and end.

## Release and branch status

- **Latest published release: [`v0.5.0`](https://github.com/cold-iced-tea/summonr/releases/tag/v0.5.0)** (2026-12-09, [`CHANGELOG.md`](../CHANGELOG.md)), shipping Linux `x86_64` and `aarch64` binaries with `SHA256SUMS`.
- **Development trunk (`master`): unreleased `0.6.0-dev`** ([`Cargo.toml`](../Cargo.toml), [`CHANGELOG.md`](../CHANGELOG.md) under `## [Unreleased]`). There is **no published `v0.6.0` release yet**. Changes on `master` after `0.5.0` include:
  - `summonr self-install`, `summonr doctor`, and `summonr core migrate` (SQLite schema 21; databases opened by `0.6.0-dev` are refused by `0.5.0`).
  - The `held` run outcome (exit code `6`, [`crates/summonr-proto/src/outcome.rs`](../crates/summonr-proto/src/outcome.rs)) and three-valued `unknown` conditions for withheld abstentions.
  - Pure `data.*` steps spending no `tool_calls` or `items` mana (bounded by `mana.time` / `limits.run_time`, default `10m`, and `limits.data_bytes`, default `1 MiB`).
  - Unified `principals` scope algebra (`summonr operator`, `summonr scope`), removing `0.5.0`'s legacy `summonr rbac` tables and commands.
  - Evidence-backed revision proposals and Model-to-Code crystallization proofs (`summonr proposal submit --revises`, `proposal candidates`, `proposal tighten`), runtime model-provenance floor (`--hold model`), and pure zero-grant `cantrip` helpers.
  - Required TLS (`tls: {cert, key}`) when `summonr listen` or `summonr mcp http` binds to a non-loopback address, and redacted stdout startup output for `summonr mcp http`.
- **Not built yet:** tracked explicitly in **[`book/src/not-built-yet.md`](../book/src/not-built-yet.md)**; unimplemented features are rejected at compile or run time rather than partially simulated.

## Capabilities by school

Summonr's documentation ([`book/src/SUMMARY.md`](../book/src/SUMMARY.md)) organizes features into eight schools:

### Built in `v0.5.0` (and `master`)

- **[Conjuration](../book/src/schools/conjuration/index.md)** — named `familiar` identities, `possess` Linux UID isolation helpers, interactive sessions (`summon`/`bid`/`bind`), cross-organization `pact` contracts, signed `reliquary` packs, and MCP/WebAssembly reagents *(an always-on resident familiar is not built yet)*.
- **[Abjuration](../book/src/schools/abjuration/index.md)** — deny-by-default hash-bound grants (`allow`/`disallow`/`--confirm`), held writes (`petition`), per-run `mana` ceilings, spending `pool`s, write `fence`s, Phase 1 signed `org` charters, and Linux agent isolation *(in `v0.5.0`, multi-operator permissions used `summonr rbac`; on unreleased `master`, they use unified `operator`/`scope` principals; org mode Phases 2–5 are not built yet)*.
- **[Divination](../book/src/schools/divination/index.md)** — live `follow` event streams, optional GPUI [`panels/`](../panels/summonr-panels/Cargo.toml) (`circle`, `petitions`, `strand`), tamper-evident `audit_log`, external chain marks/witnesses/RFC 3161 timestamps, and `summonr verify`.
- **[Necromancy](../book/src/schools/necromancy/index.md)** — local SQLite run records, Ed25519-signed `epitaph` receipts, offline `cassette` recording and replay, checkpoint `revive`/`recast`, `glean`, and `exhume` dataset export.
- **[Alchemy](../book/src/schools/alchemy/index.md)** — offline `compile`, scripted `drill`s, baseline `assay` drift checks, `sweep`/`judge`/`weigh` experiments, and provider `attune` probes.

### Partially built or new on `master`

- **[Evocation](../book/src/schools/evocation/index.md)** — shared compute `job`s, multi-stage `rite`s, and `listen` ship in `v0.5.0`; cron schedules, webhooks, and resident event triggers are **not built yet** ([`book/src/schools/evocation/triggers.md`](../book/src/schools/evocation/triggers.md)).
- **[Transmutation](../book/src/schools/transmutation/index.md)** — manual trust escalation and agent `propose_ritual` drafts ship in `v0.5.0`. Evidence-backed revision proposals (`--revises`), Model-to-Code crystallization proofs, `proposal candidates`/`tighten`, `--hold model`, and pure zero-grant `cantrip`s are on **unreleased `master`** (`0.6.0-dev`). Autonomous core-scheduled escalation without a caller is **not built yet**.

### Not built yet

- **[Enchantment](../book/src/schools/enchantment/index.md)** — example banks, automated prompt tuning, and model distillation / LoRA workflows are **not built yet**.
- **Other open boundaries** ([`book/src/not-built-yet.md`](../book/src/not-built-yet.md)) — persistent cross-run familiar memory, OS-level sandboxing (bubblewrap/Landlock) for subprocess operations inside `sandbox:` drills, org mode Phases 2–5 (remote TLS signers, approval routing, offline rechartering, OIDC/SCIM), binary file copy/move/mkdir operations in `file`, and condition-premise tracking inside loops, child rituals, and fallbacks.

## What Summonr enforces—and what it does not

Full details live in **[What Summonr does not claim](../book/src/schools/abjuration/limits.md)** and **[`SECURITY.md`](../SECURITY.md)**:

- **Per-run `mana`, not an external agent's chat loop or pre-inference prompt exactness.** `mana` meters `requests`, `tokens`, `cost`, `time`, `tool_calls`, and `items` per Summonr run (stopping at `exhausted`, exit `10`, [`book/src/tutorial/05-mana.md`](../book/src/tutorial/05-mana.md)). It cannot meter tokens an external coding agent spends talking directly to its own model provider. Generation is capped, and token overruns stop dependent work, but providers report prompt token counts only after inference—so one in-flight model call can exceed `mana.tokens` before the run halts ([`book/src/not-built-yet.md`](../book/src/not-built-yet.md)).
- **Same-user agents with shell access vs MCP-only and `agent.sock`.** `core.sock` (mode `0600`) authenticates by OS user ID. **An agent running as your OS user with shell access can connect directly to `core.sock` and act as the owner, or modify files outside Summonr directly.** In an MCP-only setup (no shell or file tools), the MCP client host—not the OS kernel—confines the model to the `summonr mcp` bridge. OS-enforced isolation against a shell-capable agent requires a separate Linux user account over `agent.sock` (`SO_PEERCRED`) or a container/VM without access to `core.sock` and Summonr's state directories ([`book/src/start/agent-isolation.md`](../book/src/start/agent-isolation.md)).
- **Approval floors, mandatory holds, stale checks, path confinement, and subprocesses.**
  - *Floors and mandatory holds:* newly created write grants default to `hold=always` (pre-floor grants migrated in schema migration 13 stayed `hold=never` unless every use in the ritual tree was unconditionally held, [`CHANGELOG.md`](../CHANGELOG.md)). Granted writes run without a petition only when every covering grant has `hold=never` **and** no other hold rule applies: step `hold:` expressions, pact-caller holds, `--hold model` provenance, withheld-abstention or partial-loop provenance (on `master`), and repository cloister rules on `cmd.write` still hold writes even under `hold=never` ([`book/src/schools/abjuration/authority.md`](../book/src/schools/abjuration/authority.md), [`book/src/not-built-yet.md`](../book/src/not-built-yet.md)).
  - *Stale-target re-checks:* `summonr petition permit` re-checks the recorded target before writing, but check and actuation are not atomic across all targets. For `file.write_text`, creating a previously missing file uses `RENAME_NOREPLACE` on Linux (falling back to plain `renameat` on `ENOSYS` or `EINVAL`, which gives no no-replace guarantee), while replacing an existing file verifies the pinned file digest and then calls `renameat` as two operations ([`crates/summonr-reagents/src/reagents/file_reagent.rs`](../crates/summonr-reagents/src/reagents/file_reagent.rs)). For `cmd.write`, `digest_command` runs as a separate subprocess before the write command and detects only changes reflected in that digest ([`crates/summonr-reagents/src/reagents/cmd_reagent.rs`](../crates/summonr-reagents/src/reagents/cmd_reagent.rs)).
  - *Reagent paths vs subprocesses:* `file` and `sight` confine paths requested through those reagents under `root` using `O_NOFOLLOW`, rejecting `..` and symlinks ([`book/src/reagents/file.md`](../book/src/reagents/file.md)). Configured `cmd` and `trial.run` subprocesses run without a shell (`exec` with cleared/allowlisted environment), as the core's OS user without an OS filesystem sandbox ([`crates/summonr-reagents/src/reagents/proc.rs`](../crates/summonr-reagents/src/reagents/proc.rs)).
- **Audit log, run epitaphs, freshness anchors, and audit status.** Administrative mutations append Ed25519-signed entries to the hash-chained `audit_log`; completed runs write Ed25519-signed `epitaphs` cross-anchored to `audit_log` via `summon.finished` (and `audit_head` on `v: 2` epitaphs on `master`, [`crates/summonr-core/src/core/audit.rs`](../crates/summonr-core/src/core/audit.rs), [`crates/summonr-core/src/core/storage.rs`](../crates/summonr-core/src/core/storage.rs)). Local verification (`summonr verify`, `summonr audit verify`) already catches missing `summon.finished` audit rows when their run epitaphs survive; an external anchor (`summonr chain mark`, peer `witness`, or RFC 3161 TSA) is required to detect a consistent whole-database rollback or loss of an unanchored tail ([`book/src/schools/divination/audit-and-evidence.md`](../book/src/schools/divination/audit-and-evidence.md)). Summonr has **not** undergone an independent third-party security audit.
