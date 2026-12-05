# Install and connect a model

Summonr is a single Rust binary with SQLite bundled. You need **Rust 1.88 or newer** (edition 2021), **Git**, and a model backend for rituals that call a model—local Ollama (`ollama pull qwen3:4b`), any OpenAI-compatible server, or Anthropic. (`cargo test` runs offline.)

## Build and install

Clone the repository and build the binary:

```bash
git clone https://github.com/cold-iced-tea/summonr
cd summonr
cargo build            # debug binary at target/debug/summonr
cargo test             # full test suite, runs offline
```

To install `summonr` onto your `PATH`:

```bash
cargo install --locked --path .     # installs to ~/.cargo/bin/summonr
```

Or install a release build to `~/.local/bin`:

```bash
cargo build --release
install -m 755 target/release/summonr ~/.local/bin/summonr
```

Verify the binary:

```console
$ summonr version
summonr 0.2.0
```

## Connect a model

Bring a real model before starting the tutorial. The tutorial examples use `ollama/qwen3:4b` (run `ollama pull qwen3:4b` once), and you can substitute any configured provider with `--model <provider>/<model>` on `summonr run`:

| Model id | Backend |
| --- | --- |
| `ollama/<name>` | Local or remote Ollama server (default `http://127.0.0.1:11434`, override with `ollama_url`, `SUMMONR_OLLAMA_URL`, or `OLLAMA_HOST`) |
| `openai/<name>` | OpenAI-compatible `/v1/chat/completions` endpoint (`openai_url` / `SUMMONR_OPENAI_URL` and `OPENAI_API_KEY`) |
| `anthropic/<name>` | Anthropic `/v1/messages` endpoint (`anthropic_url` / `SUMMONR_ANTHROPIC_URL` and `ANTHROPIC_API_KEY`) |
| `<provider>/<name>` | Named provider in `config.yaml` under `providers:` (`kind: openai \| anthropic \| ollama \| command`) |

For a local OpenAI-compatible server (llama.cpp, vLLM, LiteLLM, etc.), add a `providers:` entry to `$SUMMONR_HOME/config/config.yaml`:

```yaml
providers:
  local:
    kind: openai
    url: http://127.0.0.1:8080
    api_key_env: LOCAL_LLM_API_KEY
```

See [Configuration and files](../reference/config.md) for full provider configuration details.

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

## Build this book locally

The book is built with `mdbook`:

```bash
cargo install mdbook --locked
mdbook build book
```

Open `book/build/index.html`, or run `mdbook serve book` for live reload while editing.

---

*Replaces `getting-started/installation.md`.*
