# `colab` reagent

Scoped Google Colab runtime and file-transfer operations backed by an owner-configured remote Colab MCP server (`mcp_reagents.<name>` with `url:` and `token_command:`).

Why this reagent exists alongside generic remote `mcp_reagents`:

- **Runtime proxy token isolation:** `get_runtime` returns a short-lived `connectionInfo.token` for the runtime's HTTP proxy. Because Summonr records every step's output in evidence and cassettes, calling `get_runtime` directly from a ritual would record that secret in cleartext. `colab.upload` and `colab.download` call `get_runtime` internally, send `X-Colab-Runtime-Proxy-Token` over HTTPS (`redirects(0)`), and immediately discard the token — it never reaches any model, step output, record, epitaph, or cassette.
- **Bounded retries and reattach:** `colab.acquire_runtime` retries `create_runtime` on `DEADLINE_EXCEEDED` (same `requestId`), backs off on `FAILED_PRECONDITION` / `RESOURCE_EXHAUSTED`, and optionally falls back to a secondary accelerator. `colab.execute_wait` repeats `execute_code` with the identical `executionId` on `DEADLINE_EXCEEDED` until done or the ritual's time mana runs out.

Configure under `colab:` in `config.yaml`:

```yaml
colab:
  mcp: colab_mcp
  upload_root: /home/alice/colab-bundles
  download_root: /home/alice/colab-runs
```

## Operations

| Operation | Effect | Purpose |
| --- | --- | --- |
| `colab.acquire_runtime` | write | Create a Colab runtime with bounded retries on `DEADLINE_EXCEEDED`/`FAILED_PRECONDITION` and optional fallback accelerator (`{state, runtime, accelerator, attempts}`). |
| `colab.upload` | write | Upload a file (≤ 50 MiB) from `upload_root` to `{proxy}/api/contents/{remote_path}` as base64 JSON, keeping the proxy token internal (`{remote_path, bytes, sha256}`). |
| `colab.download` | write | Download a file (≤ 50 MiB) from `{proxy}/files/{remote_path}` into `download_root` atomically, keeping the proxy token internal (`{local_path, bytes, sha256, found}`). |
| `colab.execute_wait` | write | Execute code in a Colab session, reattaching with the same `executionId` on `DEADLINE_EXCEEDED` until done (`{state, output, truncated, duration_ms, attempts}`). |

## Grant scope keys

- **Unscoped:** grants carry empty `on` and `into`. Local filesystem boundaries are enforced by `colab.upload_root` and `colab.download_root` in `config.yaml`.

```bash
summonr allow colab-job --from colab --all
```

## Held-write binding

- **Unbound (`colab.acquire_runtime`, `colab.upload`, `colab.download`, `colab.execute_wait`):** no target-digest binding adapter; holding these writes requires `unbound: true`. (Do not hold `colab.acquire_runtime` in a ritual with `finally`, as a held write pauses the run before the runtime exists.)
