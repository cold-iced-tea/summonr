# Summonr

> Hello everyone,
>
> I'm the creator of Summonr. I wanted to put a little human shine at the top of the page before I let the magic explain itself. The idea at the heart of this thing has always been to separate the deterministic grunt work, which we already have beautiful machines for, from the magic of inference, reason and probability.
>
> I have a strong love for tabletop roleplaying games and fantasy literature, so I made an ontology that gave me handholds while trying to understand this new world. We are, after all, summoning ghosts. The sum of human knowledge has been virtualized into intelligence we can instantiate on demand. It can feel supernatural, departing so far from normal that it seems to transcend natural laws.
>
> We live in a historic moment. This is my attempt at providing a true language of spellcraft for all the modern wizards out there. A way to bridge the best of both worlds, to bring together the spiritual and the physical, and with it achieve the impossible.
>
> — Kash, [@cold-iced-tea](https://github.com/cold-iced-tea)
>
> 🎵 [Buffy Sainte-Marie — God Is Alive, Magic Is Afoot](https://youtu.be/dJynaL4gON8)

**Write exactly what your AI processes do. Summonr makes sure that's all they do.**

## What this is

AI language models are good at reading messy text and making judgment calls, and unreliable at following strict rules or doing exact arithmetic. Handing an AI direct control over your files, email, or servers is risky: a bad guess—or a hidden instruction planted inside a document it reads—can change or delete things you never meant it to touch.

Summonr is a guardrail and workflow program that sits between an AI model and a computer. Instead of giving an AI open-ended access and hoping it behaves, you write a short checklist for a specific job: which folders or tools may be read, which steps are done by ordinary computer code, where the AI is asked one bounded question, the maximum time or tokens a run may spend, and which changes must pause for a human to approve. Summonr enforces those rules outside the AI and signs a tamper-evident receipt for every run.

### A small example

Suppose you want an AI to proofread a rough note in a `notes` folder and save a clean copy in a `tidy` folder:

1. Summonr refuses to start until you explicitly grant that workflow permission to read `notes` and write `tidy`. No other folder on the computer can be opened.
2. Ordinary code reads the file, and the AI gets one budgeted request to return corrected text matching a fixed shape.
3. Before anything is written to `tidy`, Summonr pauses and holds the proposed file for your review. Nothing is saved until you approve it—and if the target file changed while waiting, approval fails safely rather than overwriting newer work.

Splitting judgment from calculation also helps accuracy: on 300 pre-registered financial arithmetic questions from the public TAT-QA benchmark ([`book/src/examples/tatqa.md`](book/src/examples/tatqa.md)), having a local Gemma 4 26B model pick the numbers and write the formula while code checked every number against the report and computed the result scored **78.0%** exact match, compared with **53.0%** when the same model answered directly (method and caveats in [`docs/walkthrough.md`](docs/walkthrough.md#5-benchmark-letting-code-do-the-arithmetic-tat-qa)).

### State today

**Working software on Linux, actively developed, not finished or independently security-audited.**

- **Published release:** **[v0.5.0](https://github.com/cold-iced-tea/summonr/releases/tag/v0.5.0)** (Linux `x86_64` and `aarch64`). This `master` branch carries unreleased development work toward `0.6.0` ([`CHANGELOG.md`](CHANGELOG.md)). macOS is untested; Windows is not supported.
- **Working today:** YAML/JSON workflows ("rituals"), deny-by-default permissions, per-run budgets ("mana"), human approval holds ("petitions"), Ed25519-signed receipts ("epitaphs") in local SQLite, offline record-and-replay tests, local and hosted model providers (Ollama, OpenAI-compatible servers, Anthropic), and an MCP server for AI coding agents.
- **Unfinished:** an always-on background assistant with scheduled or event triggers, cross-run assistant memory, OS-level sandboxing for subprocess commands in test drills, multi-host organization signing phases, and prompt-tuning/distillation tools. See [`docs/status-and-boundaries.md`](docs/status-and-boundaries.md) and [`book/src/not-built-yet.md`](book/src/not-built-yet.md).

---

## For programmers

Summonr is **not a library** imported into an agent's process. It runs as a local background service (the **core**) listening on a mode-`0600` Unix socket (`core.sock`, [`crates/summonr-core/src/core/server.rs`](crates/summonr-core/src/core/server.rs)) so permission checks, budgets, and held writes stay outside the client being checked. Note that `core.sock` authenticates by OS user ID: an agent with shell access running under your own Linux account can reach `core.sock` as you, so shell-capable agents need a separate OS user over `agent.sock` or a container ([`book/src/start/agent-isolation.md`](book/src/start/agent-isolation.md)).

### Install

On **Linux**, download a prebuilt `x86_64` or `aarch64` archive (and verify `SHA256SUMS`) from **[GitHub Releases (`v0.5.0`)](https://github.com/cold-iced-tea/summonr/releases/tag/v0.5.0)**, or build from source. Building from source requires **Git**, a **C compiler and linker** (for bundled SQLite), and **Rust 1.89+** on `master` ([`Cargo.toml`](Cargo.toml); `v0.5.0` requires Rust 1.88+):

```bash
git clone https://github.com/cold-iced-tea/summonr
cd summonr
git checkout v0.5.0          # latest published release; omit for unreleased master
cargo build --release --locked
```

### First run

Point `SUMMONR_HOME` at a temporary directory so your personal state is untouched. The zero-inference example in [`examples/01-check-manifest/`](examples/01-check-manifest/check-manifest.yaml) runs offline (`mana.requests: 0`), validates a JSON manifest, records a signed receipt, and verifies the receipt chain (output below from `master`, `0.6.0-dev`):

```console
$ export PATH="$PWD/target/release:$PATH"
$ export SUMMONR_HOME="$(mktemp -d)"
$ summonr run examples/01-check-manifest/check-manifest.yaml \
    --arg-file text=examples/01-check-manifest/good.json --wait
{
  "dependency_count": 3,
  "service": {
    "name": "checkout",
    "version": "2.4.1"
  }
}
* ELEGY AT REST (returned) · 00:00 · 0 requests · 0 tokens
$ summonr verify
✓ Verified 1 epitaph.
$ summonr core stop
The core is stopping.
```

Next steps to run locally:

- Run `summonr demo` with no model installed to replay the recorded 5-question TAT-QA run offline, or pass `--model ollama/qwen3:4b` with [Ollama](https://ollama.com) running to draft held release notes from Git history.
- Follow **[`docs/walkthrough.md`](docs/walkthrough.md)** to write a model-backed ritual (`tidy-note.yaml`), see the exit-`4` refusal before granting permissions, approve a held write (`petition permit`), rehearse the Podman on-call example, and connect an MCP coding agent as a `familiar`.

### How Summonr fits with Kash's other projects

| Project | Role |
| --- | --- |
| **[Summonr](https://github.com/cold-iced-tea/summonr)** | Out-of-process runtime and ritual language for hybrid deterministic/model workflows under scoped grants, budgets, holds, and signed receipts. |
| **[Leyline](https://github.com/cold-iced-tea/leyline)** | Incremental SQLite symbol graph and claim verifier for Rust and Python (CLI and MCP). Checks dependency-cycle baselines in Summonr CI ([`.leyline-cycle-baseline.json`](.leyline-cycle-baseline.json)) and symbol preconditions on guarded repo writes. |
| **[Scry](https://github.com/cold-iced-tea/scry)** | Headless architectural boundary verifier and blast-radius analyzer (`scry-cli`) plus an optional GPUI 3D/4D trace and codebase workbench. Enforces Summonr crate dependency wards ([`.scry-wards.toml`](.scry-wards.toml), [`.github/workflows/ci.yml`](.github/workflows/ci.yml)). |
| **[Marain](https://github.com/cold-iced-tea/marain)** | Compact, reversible wire grammar used across Leyline, Summonr ([`Cargo.toml`](Cargo.toml)), and Scry for structured graph and verification frames. |
| **[Cybernetics Lab](https://github.com/cold-iced-tea/cybernetics-lab)** | Public benchmark datasets, pre-registered assays, and lab notebooks evaluating Summonr, Scry, and Leyline. |

### Deeper documentation

- **[Walkthroughs and worked examples](docs/walkthrough.md)** — `summonr demo`, writing your first held-write ritual, MCP familiars, the Podman on-call responder, and the TAT-QA benchmark.
- **[Status, capabilities, and boundaries](docs/status-and-boundaries.md)** — `v0.5.0` vs unreleased `master`, the eight schools, what is not built yet, and security boundaries.
- **[Architecture whitepaper](docs/whitepaper-summonr-architecture.md)** — out-of-process capability confinement, dual-socket reference monitor, three-valued abstention logic, and provenance.
- **[The Summonr Book](https://cold-iced-tea.github.io/summonr/)** ([source in `book/src/`](book/src/SUMMARY.md)) — [Install](book/src/start/install.md), [Tutorial](book/src/tutorial/index.md), [Isolating your agent](book/src/start/agent-isolation.md), [CLI reference](book/src/cli-mcp/cli.md), [MCP reference](book/src/cli-mcp/mcp.md), and [What is not built yet](book/src/not-built-yet.md).
- **Repository directories:** runnable rituals in [`examples/`](examples/README.md), JSON Schema in [`schemas/`](schemas/README.md), Python definition builder prototype in [`sdk/python/`](sdk/python/README.md), [`CHANGELOG.md`](CHANGELOG.md), [`CONTRIBUTING.md`](CONTRIBUTING.md), and [`SECURITY.md`](SECURITY.md).

## License

[Apache License 2.0](LICENSE).
