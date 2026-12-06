# MCP reagents

Owner-configured external MCP (Model Context Protocol) servers declared under `mcp_reagents:` in `config.yaml`, supporting two transports:

- **Local stdio (`command:`):** For each tool call, Summonr spawns the configured binary directly (never via a shell) in its own process group, performs the JSON-RPC 2.0 handshake, invokes the single tool with a wall-clock timeout and 4 MiB line cap, and kills the process group on drop or timeout.
- **Remote Streamable HTTP (`url:`):** Sends JSON-RPC 2.0 `POST` requests (`initialize`, `notifications/initialized`, `tools/call`) to an `https://` endpoint (or loopback `http://127.0.0.1` / `http://localhost` for local tests) with redirects disabled and a 4 MiB response cap, parsing both `application/json` and `text/event-stream` replies. Optional `token_command:` runs an owner-configured command (for example `["gcloud", "auth", "print-access-token"]`) inside the core to obtain a short-lived `Authorization: Bearer` token cached up to `token_ttl_secs` (default 300 s, max 3600 s) and refreshed on HTTP `401`. Credentials are never stored in `config.yaml`, never exposed to models, and never written to records or cassettes. Optional `headers:` adds static, non-secret headers to every request (for example `x-goog-user-project: PROJECT_ID`, which Google Cloud MCP servers expect); header names that look like credentials, and headers Summonr sets itself, are refused at config load.

```yaml
mcp_reagents:
  colab_mcp:
    url: https://colaboratory.googleapis.com/mcp
    token_command: [gcloud, auth, print-access-token]
    token_env: [CLOUDSDK_CONFIG]
    token_ttl_secs: 300
    headers: {x-goog-user-project: YOUR_PROJECT_ID}
    tools:
      list_runtime_specs: {effect: read}
      create_session: {effect: write}
      delete_runtime: {effect: write}
```

## Operations

Operations are defined by the owner in `config.yaml` under `mcp_reagents.<reagent>.tools.<tool>`:

| Configured field | Effect | Purpose |
| --- | --- | --- |
| `effect: read` | read | Read-only MCP tool (replayed from cassettes; allowed in `--simulate`). |
| `effect: write` *(default)* | write | Mutating MCP tool (simulated in `--simulate` and `--replay`; may use `hold: true`). |

Any tool without an explicit `effect: read` defaults to `write` so a simulation never performs an unknown external tool.

## Grant scope keys

- **Unscoped:** MCP reagents cannot be scoped by `on:` or `into:` because Summonr does not map scope keys to arbitrary external tool schemas. Grant the tool with empty `on` and `into`:

```bash
summonr allow my-ritual --from my_mcp --select my_tool
```

## Held-write binding

MCP reagent writes have **no built-in target-digest binding adapter**. Holding an MCP write requires explicit `unbound: true` on the step (`hold: true`, `unbound: true`).

Next: [WebAssembly (`wasm`) reagents](wasm.md) · See [Conjuration, the art of calling helpers](../schools/conjuration/index.md).
