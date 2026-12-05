# Configuration and files

## Where things live

With `SUMMONR_HOME` set, or `--home PATH` on the command line, everything is under that directory:

| Path | Holds |
| --- | --- |
| `$SUMMONR_HOME/config/config.yaml` | Configuration |
| `$SUMMONR_HOME/config/mcp_token` | Secret for the MCP HTTP URL |
| `$SUMMONR_HOME/config/root.pub` | Optional Ed25519 root public key for verifying offline-signed familiar grants (`familiar register-grant`) |
| `$SUMMONR_HOME/state/summonr.db` | SQLite: rituals, grants, summons, events, petitions, baselines |
| `$SUMMONR_HOME/state/core.log` | Core log |
| `$SUMMONR_HOME/state/core.lock` | Exclusive lifetime ownership lock; never delete to bypass a live core |
| `$SUMMONR_HOME/run/core.sock` | The core's socket |

If that socket path would be longer than a Unix socket allows (about 100 bytes), the socket moves to `$XDG_RUNTIME_DIR/summonr-<hash>/`, named from the home, so two homes never share a core.

Without `SUMMONR_HOME`, the XDG locations apply:

| What | Where |
| --- | --- |
| Config | `$XDG_CONFIG_HOME/summonr` (default `~/.config/summonr`) |
| State | `$XDG_STATE_HOME/summonr` (default `~/.local/state/summonr`) |
| Socket | `$XDG_RUNTIME_DIR/summonr/core.sock`, or under the state directory if that is unset |

There is no shared `/tmp` fallback for the socket.

## `config.yaml`

```yaml
ollama_url: "http://127.0.0.1:11434"
mail_root: "/home/me/summonr/mailbox"
max_depth: 3
max_active_runs: 16
style: keyword
```

| Key | Default | Meaning |
| --- | --- | --- |
| `default_model` | unset | Model for `summonr demo` when no `--model` is supplied. |
| `ollama_url` | see below | Ollama server. `http://` is added if no scheme is given. |
| `openai_url` | `https://api.openai.com` | OpenAI-compatible endpoint for `openai/<model>` (or `SUMMONR_OPENAI_URL`) |
| `anthropic_url` | `https://api.anthropic.com` | Anthropic Messages endpoint for `anthropic/<model>` (or `SUMMONR_ANTHROPIC_URL`) |
| `providers` | none | [Named model providers](#http-model-providers) for `<provider>/<model>`. `kind: command` runs a [local program](#command-providers). |
| `pricing` | none | Per-model USD/Mtok rate card (`<provider>/<model>` or `<provider>/*`: `{input_per_mtok_usd, output_per_mtok_usd}`) used by `essence.cost` |
| `mail_root` | none | Mailbox root for the `mail` reagent. Required to use it. |
| `max_active_runs` | `16` | Maximum admitted active top-level invocations; excess requests receive `busy` |
| `repos` | none | Repositories the `git`, `gh` and `trial` reagents may act on: `NAME: {path, trunk, remote, test, disposable}`. See [Repositories](../guides/repositories.md). |
| `commands` | none | Scoped commands the `cmd` reagent may execute, by name |
| `mcp_reagents` | none | External stdio MCP servers configured as reagents, by name |
| `wasm_reagents` | none | SHA-256-pinned WebAssembly (WASI) reagents (`NAME: {module, sha256, runtime, tools, preopen_dirs, max_memory_mb, fuel, timeout_ms}`) |
| `git`, `gh` | on PATH | The `git` and `gh` programs those reagents run |
| `openssl` | on PATH | The `openssl` program used for RFC 3161 timestamps |
| `max_depth` | `3` | How deeply rituals may call rituals |
| `sight` | `{max_bytes: 10485760, max_per_step: 8}` | Limits for images sent to model steps: bytes per image and images per step. Values may only lower the defaults; a higher value is a load error. |
| `style` | `keyword` | `keyword` or `flag`: the spelling used in help and suggestions |
| `egress` | none | HTTP egress policy (`allow_hosts`, `deny_hosts`, `block_private_ips`) |
| `http_auth` | none | Named authenticated HTTP credential bindings (`NAME: {origin, header, prefix, token_env}`) |
| `petition_ttl` | none | Optional default TTL for pending petitions (e.g. `"24h"`) |
| `tls` | none | Optional PEM `cert` and `key` paths for TLS on `summonr listen` and `summonr mcp http` |
| `mcp_auth` | none | Optional OAuth 2.1 Bearer JWT verification settings for `summonr mcp http` |
| `mcp_allowed_hosts` | `[]` | Additional allowed `Host` header values (host or `host:port`) for `summonr mcp http` |
| `rbac` | `{enforce: false, require_independent_reviewer: false}` | Operator RBAC settings: require Ed25519-signed operator requests and block self-approval of held petitions |

### HTTP model providers

```yaml
providers:
  loom:
    kind: openai
    url: http://127.0.0.1:8080
    max_output_tokens: 1024
```

| Key | Meaning |
| --- | --- |
| `kind` | `openai` (default), `anthropic`, or `ollama` |
| `url` | Server URL. Required. |
| `api_key_env` | Optional name of the environment variable holding the API key. |
| `max_output_tokens` | Optional positive integer. Caps generated tokens per request across all models on this provider. |
| `attunement` | Optional schema and seed declarations for `openai` and `ollama` providers. |

Summonr applies the smallest of the provider cap, remaining token essence, and
the ritual's generation setting. See [Generation limits](ritual-format.md#generation-limits)
for the preview and record fields. Command providers have no generation-limit
argument and reject `max_output_tokens` in their configuration.

#### Provider attunement

The owner sets a provider's baseline behavior in `attunement`. A model override
inherits each field it leaves out. Use the exact model identifier after the
provider prefix as the override key.

```yaml
providers:
  local:
    kind: ollama
    url: http://127.0.0.1:11434
    attunement:
      schema: enforced
      seed: honored
      models:
        qwen3:
          seed: ignored
```

| Field | Values and runtime behavior |
| --- | --- |
| `schema` | `enforced` sends the schema through the backend's structured-output parameter. `prompt` puts it in the prompt, and Summonr validates the generated JSON locally. `none` refuses model steps that require a schema at preview and run start. |
| `seed` | `honored` declares reproducibility with a fixed seed. `ignored` produces a warning in preview and run evidence when a step sets a seed. |
| `models` | A map of model names to optional `schema` and `seed` overrides. |

Schema-free steps run in every mode. Summonr validates structured results
locally in both `enforced` and `prompt` modes. An omitted schema declaration
preserves the provider's default behavior. A provider without the entire
block, including a built-in endpoint without a provider entry, appears as
`undeclared` in preview and run evidence. Unsupported keys and values are
configuration errors. Use a live probe to check a declaration before relying on it.
[Provider attunement and probes](../attune.md)

### Command providers

A provider with `kind: command` runs a program as the model backend of
`NAME/LABEL` steps, such as a coding agent's CLI or a llama.cpp script:

```yaml
providers:
  claude:
    kind: command
    program: /usr/local/bin/claude
    args: ["-p", "--model", "${model}"]   # claude/sonnet runs with --model sonnet
    env: [HOME, PATH]                     # exactly these variables; default: the core's, minus secrets
    timeout_ms: 300000                    # default 600000
  agy:
    kind: command
    program: agy
    args: ["-p", "${prompt}"]
    stdin: none                           # the prompt goes in ${prompt}, not stdin
```

| Key | Meaning |
| --- | --- |
| `program` | The executable, run without a shell. Required |
| `args` | Arguments. `${model}` is the label after the provider name; `${prompt}` is the prompt, with `stdin: none` |
| `stdin` | `prompt` (default): the prompt is written to standard input. `none`: it goes in the one argument holding `${prompt}` |
| `cwd` | Absolute working directory; default: the system temporary directory |
| `env` | Variables passed through by name, as for [`commands:`](../guides/repositories.md). Summonr's own credentials (API keys, the key passphrase, configured token variables) are refused |
| `timeout_ms` | The most one call may take; the run's remaining time is used if shorter |

How a call works:

- **The prompt** is the step's instructions and bindings, then its prompt, then,
  for a step with a schema, a line asking for one JSON value matching it,
  followed by the schema. It is written to stdin and the stream closed. In
  argument mode a prompt that spans lines is refused (and a schema or
  instructions always add lines), as is any value that would make an argument
  start with `-`, so a prompt cannot become an option of the program.
- **The answer** is stdout, at most 4 MiB, with trailing newlines removed. A
  non-zero exit fails the call with the end of stderr. Nothing constrains the
  program's output, so a step with a schema parses and checks it afterward
  (`structure: checked afterward only` in the record). An answer that is
  exactly one ```` ```json ```` (or bare ```` ``` ````) fence is unwrapped
  first, since agent CLIs often print one. Prose around it, a second fence, or
  a mismatch make the step `invalid`, which `retry` and `fallback` handle as
  for any model.
- **Limits.** Each call is one request against `essence.requests`. Token counts
  are estimated (about four bytes per token), since a program reports none.
  `num_predict`-style caps cannot be applied. On timeout or `stop`, the
  program's whole process group is killed.
- **Records, cassettes and drift.** The recorded payload holds the program, the
  arguments with `${prompt}` unexpanded, and the prompt. Cassettes record and
  replay these calls like any model call, so a replay never runs the program.
  The drift fingerprint is a digest of the configured `program`, `args`, `cwd`,
  `env` names and `stdin`; the program is not asked for its version, so
  upgrading the program in place does not show as drift.
- Command providers take text only: a step with `images:` is refused.

### `egress`

```yaml
egress:
  allow_hosts: ["api.example.com"]
  deny_hosts: ["internal.example.com"]
  block_private_ips: true
```

- `allow_hosts`: optional list of permitted hostnames; when set, hosts not matching are refused.
- `deny_hosts`: optional list of forbidden hostnames; always refused, even if matched by `allow_hosts`.
- `block_private_ips`: when `true`, refuses loopback, private, and link-local addresses.

Unknown keys and unreadable configuration files are errors. A missing or empty file means all defaults.

The Ollama URL is taken from the first of: `ollama_url`, `SUMMONR_OLLAMA_URL`, `OLLAMA_HOST`, `http://127.0.0.1:11434`.

## Environment variables

| Variable | Effect |
| --- | --- |
| `SUMMONR_HOME` | Put config, state and socket under one directory |
| `SUMMONR_OLLAMA_URL`, `OLLAMA_HOST` | Ollama URL, when the config does not set one |
| `SUMMONR_OPENAI_URL`, `OPENAI_API_KEY` | OpenAI-compatible endpoint URL and API key |
| `SUMMONR_ANTHROPIC_URL`, `ANTHROPIC_API_KEY` | Anthropic endpoint URL and API key |
| `NO_COLOR`, `SUMMONR_PLAIN` | No colour or ornament (also implies ASCII marks) |
| `SUMMONR_ASCII` | Colour, but ASCII marks instead of other glyphs |
| `SUMMONR_KEY_PASSPHRASE` | Passphrase for encrypted Ed25519 key files |

## MCP HTTP OAuth 2.1 (`mcp_auth`)

To require OAuth 2.1 Bearer JWT authentication on `summonr mcp http` (and serve RFC 9728 Protected Resource Metadata at `/.well-known/oauth-protected-resource`), add `mcp_auth:` to `config.yaml`:

```yaml
mcp_auth:
  issuer: "https://idp.example.com"
  audience: "https://summonr.internal/mcp"
  authorization_servers:
    - "https://idp.example.com"
  required_scopes:
    - "summonr:run"
  public_key: "ed25519:..."       # EdDSA public key (or hs256_secret_env: MY_SECRET_ENV)
  clock_skew_secs: 60
```

Requests to `/mcp` or `/mcp/<token>` without a valid `Authorization: Bearer <jwt>` matching `issuer`, `audience`, `exp`, and `required_scopes` are refused with `401 Unauthorized` (`403 Forbidden` for missing scopes) and a `WWW-Authenticate` challenge pointing to `/.well-known/oauth-protected-resource`.
