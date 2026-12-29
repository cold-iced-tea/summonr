# Contributing to Summonr

Thank you for your interest in contributing to Summonr.

## Prerequisites

- **Rust 1.89+** (install via [rustup](https://rustup.rs/))
- A **C compiler and linker** (for bundled SQLite)
- **Git** and **Python 3** (for offline integration checks)
- **mdBook** (optional, for building `book/`)
- Platform: **Linux** is supported and tested in CI. macOS is untested; Windows is unsupported.

## Build and test

```bash
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
cargo test --manifest-path panels/Cargo.toml -p panels-model --locked
cargo build --workspace --locked
```

## Verification scripts

CI runs these offline checks against the repository and freshly built debug binary (`target/debug/summonr`):

```bash
python3 -B scripts/check_crate_boundaries.py
python3 -B scripts/test_pre_pr_fence.py
python3 -B scripts/check_offline.py
python3 -B scripts/check_authority.py --self-test
python3 -B scripts/check_authority.py
python3 -B scripts/check_jobs.py
python3 -B scripts/check_stdlib.py
python3 -B scripts/check_reliquary.py
python3 -B scripts/check_rites.py
PYTHONPATH=sdk/python python3 -B -m unittest discover -s sdk/python/tests
```

When editing documentation under `book/src/`:

```bash
mdbook build book
```

## Authority decision-path rule

Every authority decision goes through `Core::authorize` (`crates/summonr-core/src/core/principal/authorize.rs`). `scripts/check_authority.py` enforces this in CI across `src/**/*.rs` and `crates/**/*.rs` (blocking handler-local `org_allows`, actor-string role-suffix tests, `audit::current_actor()` / `geteuid()` authority decisions, direct `familiars.allowed` checks, `check_model_authority` side gates, and unledgered core host-file writes); add an allowlist entry only with a ledgered reason.

## CLI grammar pairing rule

Summonr's CLI supports both **flag spelling** (e.g. `summonr run foo --arg count=10 --wait`) and **keyword spelling** (e.g. `summonr invoke foo given count=10 then return`).

- Every new verb in `src/grammar.rs` (`VERBS`) must declare its `Arity` on `VerbDef` and be documented in `src/cli/help.rs` (`SPECS`) and `book/src/cli-mcp/cli.md`.
- Every new clause/flag in `CLAUSE_DEFS` must pair its keyword form and `--flag` form, round-trip through `grammar::parse` and `grammar::render`, and pass `cargo test cli::help::`.

## Security issues

Please report security vulnerabilities privately via [SECURITY.md](SECURITY.md) rather than opening a public issue or PR.
