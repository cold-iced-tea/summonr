# Contributing: architecture, source map, and tests

Summonr is a single Rust binary (edition 2021, Rust 1.88+, bundled SQLite) plus an optional GPUI desktop crate under `desktop/`.

## Architecture overview

1. **Core daemon (`src/core.rs`, `src/core/*`):** owns the SQLite database (`state/summonr.db`), exclusive state lock (`core.lock`), Ed25519 identity key, hash-chained `audit_log` and `epitaphs`, grants, petitions, active runs, sessions, jobs, rites, pacts, and reliquary packs. Listens on a mode-`0600` local Unix socket (`core.sock`) speaking length-prefixed JSON-RPC 2.0 (`src/ipc_frame.rs`, `src/rpc.rs`).
2. **Ritual language (`src/ritual/*`, `src/stdlib.rs`, `src/schema.rs`):** offline parser, static type-checker, expression evaluator, template engine, JSON Schema validator, `mana.requests: 0` reachability checker, and pure `data.*` standard library.
3. **Execution engine (`src/exec.rs`, `src/backend.rs`, `src/command_backend.rs`, `src/cassette.rs`):** executes steps, `each`, `if`, `retry`, `fallback`, `finally`, child rituals, mana metering, cassette recording/replay, and model backend adapters (Ollama, OpenAI-compatible, Anthropic, `kind: command`).
4. **Reagents (`src/reagent.rs`, `src/reagents/*`):** scoped tool dispatch, grant matching (`src/scope.rs`), target digesting, and write fences.
5. **Clients (`src/main.rs`, `src/cli/*`, `src/mcp.rs`, `src/workbench.rs`, `src/tui.rs`, `desktop/`):** thin CLI, MCP stdio/HTTP server, Ratatui workbench and observer (`scry`), and GPUI desktop client.

## Source map

| Path | Responsibility |
| --- | --- |
| `src/main.rs`, `src/grammar.rs`, `src/cli/` | Dual-spelling CLI parser (`help.rs`, `invoke.rs`, `core.rs`, `eval.rs`, `proposal.rs`, `session.rs`, `trust.rs`, `work.rs`) and JSON envelope (`src/envelope.rs`) |
| `src/ritual/` | Ritual YAML/JSON parsing (`parse.rs`), types (`types.rs`), expressions (`expr.rs`), templates (`template.rs`), static validation & effect plan (`validate.rs`), linting (`lint.rs`) |
| `src/stdlib.rs` | Pure `data.*` operations (no I/O, clocks, network, or models) |
| `src/reagent.rs`, `src/reagents/` | Reagent dispatch and built-in tools: `file_reagent.rs`, `http_reagent.rs`, `git_reagent.rs`, `gh_reagent.rs`, `mail_reagent.rs`, `cmd_reagent.rs`, `sight_reagent.rs`, `trial_reagent.rs`, `mcp_reagent.rs`, `wasm_reagent.rs` |
| `src/exec.rs`, `src/backend.rs`, `src/command_backend.rs` | Step execution, mana enforcement, model backends, cancellation (`src/cancel.rs`, `src/cancellable_http.rs`) |
| `src/core.rs`, `src/core/` | SQLite schema, startup integrity verification (`audit.rs`), receipts (`epitaphs.rs`), petitions (`petitions.rs`), proposals (`proposals.rs`), RBAC (`operators.rs`, `rbac.rs`), org tree (`org.rs`, `src/charter.rs`), familiars (`familiars.rs`), sessions (`sessions.rs`), jobs (`job_service.rs`, `src/jobs.rs`), rites (`rites.rs`, `src/rite.rs`), pacts (`pacts/`, `src/pact.rs`), reliquary (`reliquary.rs`, `src/reliquary.rs`), assays/drills/experiments (`assays.rs`, `drills.rs`, `experiments.rs`), attune (`attune.rs`, `src/attune.rs`), witnesses (`witness.rs`, `src/tsa.rs`) |
| `src/mcp.rs` | MCP stdio and Streamable HTTP server (20 built-in tools + `ritual_<name>`), familiar Ed25519 signing, OAuth 2.1 verification |
| `src/workbench.rs`, `src/tui.rs` | Ratatui command workbench and `scry` observer |
| `desktop/` | Optional GPUI desktop client (separate `Cargo.lock`) |

## Running tests and verification scripts

All unit and integration tests run offline without a model server:

```bash
# Full Rust test suite
cargo test

# Offline end-to-end smoke checks (compiler, signed proposals, MCP handoff, HTTP boundaries, book links)
python3 -B scripts/check_offline.py

# Verify all 91 built-in reagent operations in book/src/reagents/ match src/
python3 -B scripts/check_reference_ops.py

# Build the book (requires mdbook)
mdbook build book

# Build the optional GPUI desktop client
cargo build --manifest-path desktop/Cargo.toml --locked
```

Always use a temporary `SUMMONR_HOME` (`export SUMMONR_HOME="$(mktemp -d)"`) when running manual CLI checks so your personal grimoire is untouched.

See also: [The core and its files](../runtime/core.md) · [What is not built yet](../not-built-yet.md).

---

*Replaces `guides/development.md` and `architecture/`.*
