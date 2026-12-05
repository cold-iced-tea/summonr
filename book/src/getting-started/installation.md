# Installation

Summonr is a single Rust binary. You need a Rust toolchain (Rust 1.88+, edition 2021) and Git. To use real models, you also need an [Ollama](https://ollama.com) server or an OpenAI-compatible / Anthropic API endpoint.

## Build

```bash
git clone https://github.com/cold-iced-tea/summonr
cd summonr
cargo build            # debug build at target/debug/summonr
cargo test             # the test suite runs without a model
```

To put it on your `PATH`:

```bash
cargo install --locked --path .     # installs to ~/.cargo/bin/summonr
```

If `~/.local/bin` is already on your PATH, you can instead install a release build there:

```bash
cargo build --release
install -m 755 target/release/summonr ~/.local/bin/summonr
```

Then, from any directory:

```bash
summonr                # command workbench + live sidebar
summonr daemon         # small daemon status panel
summonr scry            # dedicated run-and-evidence observer
```

This is a normal local application, not confined to the demo environment.
`SUMMONR_HOME` selects an isolated workspace only when you set it. A fresh terminal
uses your normal user state unless you have configured that variable globally.
Opening the UI starts the core if needed; leaving the UI leaves the core running.
Rebuild and repeat the install command after source changes to update the installed copy.

SQLite is bundled, so there is no separate database to install.

## Model backends

Summonr talks to built-in and named model backends:

| Model id | What it is |
| --- | --- |
| `ollama/<name>` | A model served by Ollama, for example `ollama/qwen3:4b` |
| `openai/<name>` | An OpenAI-compatible `/v1/chat/completions` endpoint (OpenAI, OpenRouter, vLLM, llama-server, LM Studio) |
| `anthropic/<name>` | An Anthropic Messages `/v1/messages` endpoint |
| `<provider>/<name>` | A custom provider defined under `providers:` in `config.yaml` (`kind: openai \| anthropic \| ollama`) |

Point Summonr at Ollama with `ollama_url` in the [config file](../reference/config.md), or with the `SUMMONR_OLLAMA_URL` or `OLLAMA_HOST` environment variables (default `http://127.0.0.1:11434`). For OpenAI and Anthropic endpoints, configure `openai_url` / `anthropic_url` (or `SUMMONR_OPENAI_URL` / `SUMMONR_ANTHROPIC_URL`) and set `OPENAI_API_KEY` / `ANTHROPIC_API_KEY`.

With Ollama running, download the model used in these walkthroughs with `ollama pull qwen3:4b`. You can also use a model served by an OpenAI-compatible or Anthropic provider.

## Keep experiments separate

`SUMMONR_HOME` puts the socket, state and config under one directory. Use it whenever you are trying things out, so your real grimoire is never touched:

```bash
export SUMMONR_HOME=/tmp/summonr-sandbox
```

With a model available, `summonr demo` creates and removes its own temporary `SUMMONR_HOME` and Git repository. It uses `--model`, a usable `default_model`, or a model discovered from Ollama, in that order. It exits with setup instructions if it cannot select a model. See [Configuration and files](../reference/config.md) for where things live without it.
Use `summonr demo --yes --json` for an approved scripted run or omit `--yes` to decide at the prompt. JSON mode prints the prompt on stderr and the result envelope on stdout. The envelope reports `model_response`, `refusal`, `budget`, the exact `held_petition.arguments`, and the final `after_permit.status`.

## Check it works

```bash
summonr version
summonr help
summonr core status
summonr core restart            # gracefully stop (if idle) and start a fresh core
summonr core stop
```

`version` and `help` do not need the core to be running. Any command that does need it starts the core automatically; `core restart` is the fastest way to reload a freshly installed binary without losing state.

## Build this book

The HTML documentation is built separately from the Summonr binary:

```bash
cargo install mdbook --locked
export PATH="$HOME/.cargo/bin:$PATH"
mdbook build book
```

Run these commands from the repository root. Open `book/build/index.html` in a browser, or use `mdbook serve book` for a local preview that rebuilds when you edit a chapter. If `mdbook` is already installed but the command is unavailable, check that its installation directory is on your `PATH`.
