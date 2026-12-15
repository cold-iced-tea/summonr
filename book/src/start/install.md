# Install and `summonr demo`

> *In that moment Ged understood the singing of the bird, and the language of the water falling in the basin of the fountain, and the shape of the clouds, and the beginning and end of the wind that stirred the leaves; it seemed to him that he himself was a word spoken by the sunlight.*
>
> — Ursula K. Le Guin, *A Wizard of Earthsea*

Summonr is a single Rust binary with SQLite bundled. **Linux** is supported; **macOS** is untested; **Windows** is unsupported (the local core uses Unix domain sockets and `SO_PEERCRED`).

You need:
- **Rust 1.88 or newer** (edition 2021) — install via [rustup](https://rustup.rs/) (`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`) or update an existing install with `rustup update stable`
- a **C compiler and linker** (for bundled SQLite) and **Git**
- a real model backend for rituals that call a model—local Ollama (`ollama serve` + `ollama pull qwen3:4b`), any OpenAI-compatible server, or Anthropic. (`cargo test` runs offline once the Cargo cache is populated.)

## Build and install

Clone the repository and build the binary (a cold build fetches Rust crate dependencies):

```bash
git clone https://github.com/cold-iced-tea/summonr
cd summonr
cargo build            # debug binary at target/debug/summonr
cargo test             # full test suite (offline once Cargo cache is populated)
```

To use the debug binary in the current shell only: `export PATH="$PWD/target/debug:$PATH"`.

### Install one binary

Install with `summonr self-install`, run from the release build you just made. It installs **one** binary at a canonical path (`/usr/local/bin/summonr` unless you pass `--bin-dir DIR`) and turns every other copy it finds (on `PATH`, `~/.local/bin`, `~/.cargo/bin`, and MCP client configs) into a link to it. Several separate copies drift apart; one file with links cannot.

```bash
git fetch origin && git checkout v0.6.0     # a tagged commit on origin/master
cargo build --release --locked -j 4
./target/release/summonr self-install
```

It refuses to install unless the binary was built from a clean checkout (no modified, staged or untracked files) at a commit tagged `v<crate version>` on `origin/master`. To install anything else, pass `--dev`: the build is then marked dev in its version (`summonr 0.6.0-dev (…, dirty, …)`), so it can never pass for a release. It also refuses when a state database it would serve is at a newer schema than the binary (a downgrade).

`self-install` never runs as root and never calls `sudo`. When the canonical directory belongs to root, it prints the exact commands instead, and you run them yourself:

```console
$ ./target/release/summonr self-install
Run as root, in order (the hash check stops a swapped file):
  sudo install -m 0755 -o root -g root -T /home/alice/summonr/target/release/summonr /usr/local/bin/.summonr-staged
  echo '3f1c…  /usr/local/bin/.summonr-staged' | sha256sum -c -
  sudo /usr/local/bin/.summonr-staged self-install --system --sha256 3f1c… --bin-dir /usr/local/bin
next: run the root commands above, then run this same `summonr self-install` again to link the other copies
```

The root step copies the build into the root-owned directory first, checks its hash with `sha256sum` before root executes it, and then writes only `/usr/local/bin/summonr`: through directory handles that never follow symlinks, into a directory only root can write, via an exclusive temporary file and an atomic rename, and it reads the result back to check the hash. The previous binary is kept as `summonr.prev`. It runs no git, no build and no links as root. Run the same `self-install` again as your user to link the other copies. Systemd units that start summonr from another path get exact drop-in commands to run.

`--dry-run` shows what would happen. On a machine without a system service you can keep everything in your home: `./target/release/summonr self-install --bin-dir ~/.local/bin`.

### Check the install

```console
$ summonr --version
summonr 0.6.0 (1a2b3c4d5e6f, schema 21)
$ summonr doctor
```

`summonr --version` names the crate version, the commit, a dirty or dev marker when there is one, and the state database schema the binary reads. `summonr doctor` (read-only) finds every summonr on `PATH`, in systemd units (user and system), in MCP client configs (Claude Code, Claude Desktop, Gemini CLI, Antigravity, Codex, Cursor), and among your running processes, and exits `12` when copies differ by content or build, or a process still runs a replaced binary. It reads each copy's build from its bytes; it never executes what it finds. To upgrade, follow [Upgrading and recovering](../runtime/upgrading.md).

## Connect a model

Bring a real model before running `summonr demo` or the tutorial. With Ollama, start the server (`ollama serve` if not already running) and pull the default model (`ollama pull qwen3:4b`). You can also use any OpenAI-compatible or Anthropic endpoint by passing `--model PROVIDER/MODEL` or setting `default_model` in `config.yaml`:

| Model id | Backend |
| --- | --- |
| `ollama/MODEL` | Local or remote Ollama server (default `http://127.0.0.1:11434`, override with `ollama_url`, `SUMMONR_OLLAMA_URL`, or `OLLAMA_HOST`) |
| `openai/MODEL` | OpenAI-compatible `/v1/chat/completions` endpoint (`openai_url` / `SUMMONR_OPENAI_URL` and `OPENAI_API_KEY`) |
| `anthropic/MODEL` | Anthropic `/v1/messages` endpoint (`anthropic_url` / `SUMMONR_ANTHROPIC_URL` and `ANTHROPIC_API_KEY`) |
| `PROVIDER/MODEL` | Named provider in `config.yaml` under `providers:` (`kind: openai \| anthropic \| ollama \| command`) |

For a local OpenAI-compatible server (llama.cpp, vLLM, LiteLLM, etc.), write `$SUMMONR_HOME/config/config.yaml` (or `~/.config/summonr/config.yaml` when `SUMMONR_HOME` is unset) and export the key variable in your shell:

```yaml
default_model: local/qwen
providers:
  local:
    kind: openai
    url: http://127.0.0.1:8080
    api_key_env: LOCAL_LLM_API_KEY
```

`summonr demo` checks the provider's model list before running. See [Configuration and providers](../runtime/config.md) for full provider configuration details.

## Run `summonr demo`

Run `summonr demo` inside any Git repository (outside a repo, it uses a small disposable playground). It reads recent Git history (`git.log`, read-only on that repo), counts and groups commits in deterministic `data` code, asks one bounded model step to draft release notes, holds writing `RELEASE-NOTES.draft.md` as a **petition**, prints what it was allowed to touch and spent, verifies the signed **epitaph**, and deletes its ephemeral `SUMMONR_HOME`.

- **Interactive prompt:** at `Write this draft? [y/N]`, pressing **Enter** declines cleanly (`Draft declined. No file written.`). Type `y` to write `RELEASE-NOTES.draft.md`, or pass `--yes` for non-interactive scripts.
- **No model available:** if no usable real model is found, `summonr demo` prints setup instructions and exits **`8`** (with `--json`, returns error code `backend_unavailable`). Run `summonr demo --boundaries` for the prompt-injection, budget-stop, and bound-commit scenario, or `summonr demo --help` for all flags.

*(Pasted output below comes from Gemma 4 26B on a local OpenAI-compatible server configured as `gemma/local-worker`, run in a clone of the Summonr repo; run with `--model ollama/qwen3:4b` or omit `--model` to use your configured default or local Ollama.)*

```console
$ summonr demo --model gemma/local-worker
SUMMONR DEMO · release notes for ~/code/summonr
30 commits, 2 authors, 384 files (counted in code)
Commit types: 10 other, 1 chore, 5 fix, 6 feat, 1 test, 6 docs, 1 bench

Model (gemma/local-worker) drafted a held write to RELEASE-NOTES.draft.md:

# Version 0.3.0 Release

## Highlights

- Renamed essence to mana
- Introduced organizational tree features including charters and scopes
- Added demo capabilities for model refusal and budget management
- Implemented per-provider output caps and attunement

## Fixes

- Improved system robustness regarding limits, migrations, and lock safety
- Refined grammar rules for keyword scopes and organizational charters
- Resolved issues with authority and evidence fundamentals
- Fixed flaky behavior in fake HTTP backends

This release introduces organizational tree structures, renames essence to mana, and improves system robustness and grammar precision.

Write this draft? [y/N]
Draft declined. No file written.
Allowed: read the git log of this repo; write one file (held). Nothing else.
Spent: 1 of 1 model requests, 950 tokens.
Receipt: verified.
Next: have your agent write a ritual for you → https://github.com/cold-iced-tea/summonr/blob/master/book/src/tutorial/03-your-agent-writes-one.md
```

Pass `--json` (`summonr demo --yes --json`) to inspect the structured JSON envelope.

## Isolate experiments with `SUMMONR_HOME`

Without `SUMMONR_HOME`, Summonr uses your default user state and **grimoire** (your store of saved rituals). Whenever you experiment or follow a tutorial, point `SUMMONR_HOME` at a temporary directory so your real state is never touched:

```bash
export SUMMONR_HOME="$(mktemp -d)"
```

Commands that need the **core** (Summonr's background service) start it automatically on first use. Check or stop it explicitly with:

```console
$ summonr core status
No core is running. Any command starts one.
$ summonr core stop
No core is running.
```

After rebuilding or reinstalling the binary, run `summonr core restart` to reload the core without losing state.

## Build this book and run checks locally

The book requires `mdbook`, and offline verification scripts live in `scripts/` (including `scripts/check_offline.py` and `scripts/release-check.sh`):

```bash
cargo install mdbook --locked
mdbook build book
python3 -B scripts/check_offline.py
```

Open `book/build/index.html`, or run `mdbook serve book` for live reload while editing.
