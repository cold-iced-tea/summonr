# Configuration and providers

Summonr reads `$SUMMONR_HOME/config/config.yaml` (or `~/.config/summonr/config.yaml`). Unknown keys and unreadable config files are load errors; a missing or empty file uses all defaults.

## Top-level `config.yaml` keys

| Key | Default | Meaning |
| --- | --- | --- |
| `default_model` | unset | Default model for `summonr demo` when `--model` is omitted |
| `resident` | `[]` | Full model IDs (for example `[ollama/qwen3:8b]`) kept loaded across runs: runs, assays, and attune probes never unload them, and Ollama requests send `keep_alive: -1` instead of `"10m"`. Trade-off: the model stays pinned in GPU memory, so other models may not fit beside it |
| `ollama_url` | see below | Ollama server URL (`http://` added if no scheme is given) |
| `openai_url` | `https://api.openai.com` | OpenAI-compatible `/v1/chat/completions` base URL for `openai/<model>` |
| `anthropic_url` | `https://api.anthropic.com` | Anthropic `/v1/messages` base URL for `anthropic/<model>` |
| `providers` | none | Named HTTP or `kind: command` model providers for `<provider>/<model>` |
| `pricing` | none | Per-model USD/Mtok rate card (`<provider>/<model>` or `<provider>/*`: `{input_per_mtok_usd, output_per_mtok_usd, cached_input_per_mtok_usd?}`) used by `mana.cost` |
| `shadow_costs` | none | Optional transaction-cost rates (`{petition_review_usd?, retry_usd?, validation_failure_usd?}`). Reported on runs, `pool_draws`, `pool list`, and `experiment weigh`; never deducted from a spending pool's monetary budget. See [Shadow costs](../schools/abjuration/pools.md#shadow-costs-transaction-costs) |
| `pools` | none | Spending pools: `{cost?, tokens?, requests?, time?, every, warn_at?, kind?, expires?, owner?, cost_center?, familiars?, rituals?}` per name (at least one of `cost`, `tokens`, `requests`, or `time`); a standing budget over a rolling window that lowers matching runs' ceilings. `warn_at` defaults to `[50, 80]`; `kind` is `production` (default) or `exploration` (for `experiment sweep`). See [Spending pools](../schools/abjuration/pools.md) |
| `costs` | none | Declared prices for operations that cost money: `reagent.tool` or `cmd:NAME` → a cost like `"$0.40"`. Charged to the run's cost ceiling and pools when the operation is authorized, before it runs or is held. See [Priced operations](../schools/abjuration/pools.md#priced-operations) |
| `max_active_runs` | `16` | Maximum admitted active top-level runs (`busy` when full) |
| `max_depth` | `3` | Maximum ritual-to-ritual call nesting depth |
| `style` | `keyword` | `keyword` or `flag`: spelling used in help and suggestions |
| `repos` | none | Repositories for `git`, `gh`, and `trial`: `NAME: {path, trunk, remote, test, test_env, disposable, worktree_root}` |
| `mail_root` | none | Mailbox root required by the `mail` reagent |
| `commands` | none | Named allowlisted programs for the `cmd` reagent (optional `timeout_ms` up to `14400000` / 4h; `env` required and `env_optional` pass-through variable names, see [`cmd`](../reagents/cmd.md#environment)) |
| `mcp_reagents` | none | External local stdio (`command`) and remote Streamable HTTP (`url`) MCP servers configured as reagents (see [`mcp`](../reagents/mcp.md)) |
| `colab` | none | Scoped Google Colab runtime and file-transfer reagent (`{mcp, upload_root, download_root}`, see [`colab`](../reagents/colab.md)) |
| `wasm_reagents` | none | SHA-256-pinned WebAssembly (WASI) reagents |
| `git`, `gh`, `openssl` | on `PATH` | Explicit executable paths for `git`, `gh`, and RFC 3161 timestamps |
| `git_env` | `[]` | Explicit environment variable names passed through to `git` (for example `["SSH_AUTH_SOCK"]` for passphrase-protected SSH keys); Summonr's own sensitive variables are refused |
| `gh_env` | `[]` | Explicit environment variable names passed through to `gh` (for example `["GH_TOKEN"]`); child processes clear the environment and inherit only a minimal non-secret baseline (`PATH`, `HOME`, `LANG`, `TERM`, `TMPDIR`, `USER`, `XDG_*`) |
| `sight` | `{max_bytes: 10485760, max_per_step: 8}` | Image limits for `sight` (may only lower the defaults; higher values fail to load) |
| `limits` | `{data_bytes: 1048576, run_time: 10m}` | Owner-only runtime limits: `data_bytes` sets the encoded JSON byte ceiling for `data.*` values (default 1 MiB; must be between `65536` / 64 KiB and `16777216` / 16 MiB). `run_time` is the wall-clock deadline for a run whose ritual sets no `mana.time` (default `10m`; must be more than zero), so every run ends. Rituals, `mana`, familiars, and MCP callers cannot raise them |
| `egress` | none | HTTP egress policy (`allow_hosts`, `deny_hosts`, `block_private_ips`) |
| `http_auth` | none | Named HTTP credential bindings (`NAME: {origin, header, prefix, token_env}`) |
| `petition_ttl` | none | Optional default TTL for pending petitions (for example `"24h"`). It is also the ceiling for a held step's own [`petition_ttl`](../language/ritual-format.md#1-operation): a ritual whose step value exceeds it fails to compile |
| `tls` | none | PEM `{cert, key}` paths for TLS on `summonr listen` and `summonr mcp http` (required for non-loopback addresses; plain HTTP is loopback-only) |
| `peer_tls` | none | Which certificate to expect from a pinned peer: `PEER: {ca: /path/to/cert.pem}`. See [A home-made certificate for a peer](#a-home-made-certificate-for-a-peer-peer_tls) |
| `mcp_auth` | none | Optional OAuth 2.1 Bearer JWT verification for `summonr mcp http` |
| `mcp_allowed_hosts` | `[]` | Additional allowed `Host` headers for `summonr mcp http` |
| `rbac` | `{enforce: false, require_independent_reviewer: false}` | Require Ed25519-signed operator requests and block self-approval of petitions |
| `agents` | none | Linux-only `SO_PEERCRED` agent socket (`agent.sock`, mode `0660`, group-owned): `{group, dir?, users: {OS_USER: {familiar: NAME}}, possession_env?: [VAR...]}`. `possession_env` allowlists extra non-sensitive env vars for `summonr launch`/`possess` (Summonr's own sensitive variables are always refused). Unknown OS users, missing familiars, or the owner's own UID are startup errors. |

The Ollama URL resolves in order: `ollama_url`, `SUMMONR_OLLAMA_URL`, `OLLAMA_HOST`, `http://127.0.0.1:11434`.

## HTTP model providers

Define named providers under `providers:` to target local OpenAI-compatible servers (llama.cpp, vLLM, LiteLLM), secondary Ollama hosts, or Anthropic proxies:

```yaml
providers:
  local:
    kind: openai          # openai (default), anthropic, or ollama
    url: http://127.0.0.1:8080
    api_key_env: LOCAL_LLM_API_KEY
    max_output_tokens: 1024
    context:              # optional per-model context windows in tokens (or "*" default)
      qwen3: 32768
    attunement:
      schema: enforced    # enforced | prompt | none
      seed: honored       # honored | ignored
      models:
        qwen3:
          seed: ignored
          context: 32768
```

- **`max_output_tokens`**: caps generated tokens per request across all models on this provider. Summonr applies the smallest of the provider cap, remaining token mana, and the ritual's generation setting.
- **`context`**: optional per-model context window sizes in tokens (`{model: tokens}`, or `"*"` as a provider default) for HTTP providers. For Ollama providers, Summonr also learns the window automatically from `/api/show` (`model_info.*.context_length` and any loaded `num_ctx`) and sets `options.num_ctx` explicitly on `/api/chat` requests so Ollama's default window does not silently truncate prompts. The value is sized to the request, not the window: the estimated prompt plus output room (the generation cap, or 2,048 tokens without one), at least 4,096, rounded up to a power of two and capped at the window. Asking for a model's whole advertised window (262,144 tokens for many current models) would allocate a KV cache far larger than most GPUs; rounding keeps consecutive requests on the context already loaded. A step's own `num_ctx` setting always wins. Before sending a model call, Summonr estimates prompt size conservatively (`ceil(chars / 3)` plus `256` tokens per attached image); if `estimated_prompt_tokens + max(output_allowance, 1)` exceeds the known window, the step fails with `context_window_exceeded` and records a `model.refused` event without sending a request.
- **`attunement`**: declares how an `openai` or `ollama` provider handles `schema` (`enforced`, `prompt`, or `none`), `seed` (`honored` or `ignored`), and optional learned `context` window (in tokens), with optional per-model overrides under `models:`. Verify declarations with [Attune](../schools/alchemy/attune.md).

## Command providers (`kind: command`)

Run a local CLI program as a model backend (`NAME/LABEL`) without a shell:

```yaml
providers:
  claude:
    kind: command
    program: /usr/local/bin/claude
    args: ["-p", "--model", "${model}"]
    env: [HOME, PATH]
    timeout_ms: 300000
```

- `stdin`: `prompt` (default, writes prompt to stdin and closes it) or `none` (passes `${prompt}` in one argument; multiline prompts or values starting with `-` are refused).
- `cwd`: absolute working directory (defaults to the system temporary directory).
- `env`: allowlisted environment variable names. Summonr's own credentials (API keys, key passphrase, configured token vars) are always refused.
- Output is read from stdout (max 4 MiB). A single ```` ```json ```` or ```` ``` ```` fence is unwrapped before local schema validation (`checked afterward only`). Token usage is estimated (~4 bytes/token), `max_output_tokens` is rejected in config, and `images:` steps are refused. On timeout or `stop`, the process group is killed.

## A home-made certificate for a peer (`peer_tls`)

Calls to a pinned peer over `https://` accept certificates from public authorities. To reach a peer that has a self-signed certificate, or one from your own authority, name that certificate for that one peer:

```yaml
peer_tls:
  office:
    ca: /etc/summonr/office.pem
```

- `ca` is the absolute path of a PEM file that holds exactly one certificate and nothing else. A second certificate, or a key beside it, is an error. The file holds no secret.
- Name the peer's own self-signed certificate and the peer must show one made with that certificate's key. Name the certificate of an authority and the peer may show any certificate that authority issued for its host, so do that only for an authority you run.
- For that peer it replaces the public authorities. Every other peer, and every other HTTPS request, is checked as before.
- The certificate must be in date and name the host in the peer's URL. A peer reached by IP address needs that address as an `IP:` alternative name.
- A missing or unreadable file, or a peer pinned at an `http://` URL, is an error. Summonr never falls back to the public authorities or to plain HTTP.
- The core reads the setting at start, so restart it after a change. It reads the certificate file at each call, so a file that is missing or wrong shows up when the peer is called, not at start.

**How long the trust lasts.** The setting belongs to the peer's *name*, not to its address or its signing key. It stays in force until you take it out of `config.yaml`:

- `summonr peer remove office` leaves it in place, and a peer added later under the name `office`, at any address, is checked against the same certificate.
- Moving a peer to a new address (remove, then add) therefore keeps the trust. The certificate still has to name the new host, so a peer reached by IP address needs a new certificate.
- Add the peer back before the core restarts if it has ever witnessed your history. A core that starts without that peer's key cannot check its countersignatures and refuses every request, `peer add` included.
- When a name goes to a different machine, replace the certificate or remove the setting first. The peer's signing key is pinned separately, by `peer add`.

To make a certificate for a listener at `192.0.2.10`, valid for about two years:

```bash
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 800 \
  -subj "/CN=summonr listener" -addext "subjectAltName=IP:192.0.2.10" \
  -addext "basicConstraints=critical,CA:FALSE" -keyout listener.key -out listener.pem
chmod 600 listener.key
```

The listener's config gets `tls: {cert, key}`; each caller gets a copy of `listener.pem` only. Note when it runs out: after that date calls to the peer fail until both sides have a new one.

## HTTP egress (`egress`) and MCP OAuth 2.1 (`mcp_auth`)

```yaml
egress:
  allow_hosts: ["api.example.com"]
  deny_hosts: ["internal.example.com"]
  block_private_ips: true

mcp_auth:
  issuer: "https://idp.example.com"
  audience: "https://summonr.internal/mcp"
  authorization_servers: ["https://idp.example.com"]
  required_scopes: ["summonr:run"]
  public_key: "ed25519:..."       # or hs256_secret_env: MY_SECRET_ENV
  clock_skew_secs: 60
```

`deny_hosts` always overrides `allow_hosts`; `block_private_ips: true` blocks loopback, private, and link-local addresses. When `mcp_auth` is configured, `summonr mcp http` serves RFC 9728 metadata at `/.well-known/oauth-protected-resource` and rejects unauthenticated requests with `401` (`403` for missing scopes).

## Environment variables

| Variable | Effect |
| --- | --- |
| `SUMMONR_HOME` | Put config, state, and socket under one directory |
| `SUMMONR_OLLAMA_URL`, `OLLAMA_HOST` | Fallback Ollama URL when `ollama_url` is unset |
| `SUMMONR_OPENAI_URL`, `OPENAI_API_KEY` | OpenAI-compatible URL and API key |
| `SUMMONR_ANTHROPIC_URL`, `ANTHROPIC_API_KEY` | Anthropic URL and API key |
| `SUMMONR_KEY_PASSPHRASE` | Passphrase for encrypted Ed25519 key files |
| `NO_COLOR`, `SUMMONR_PLAIN` | Disable color and ornament (implies ASCII marks) |
| `SUMMONR_ASCII` | Keep color, use ASCII glyphs |
| `SUMMONR_REDUCED_MOTION` | Disable desktop animations |
