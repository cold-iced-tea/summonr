# `colab` reagent

Scoped Google Colab runtime and file-transfer operations backed by an owner-configured remote Colab MCP server (`mcp_reagents.<name>` with `url:` and `token_command:`).

Why this reagent exists alongside generic remote `mcp_reagents`:

- **Runtime proxy token isolation:** `get_runtime` and `list_runtimes` return a short-lived `connectionInfo.token` for the runtime's HTTP proxy. Summonr enforces isolation in code: config load refuses `get_runtime` under `mcp_reagents.<colab.mcp>.tools`, every response from that MCP server has `connectionInfo` scrubbed recursively before it can become step output, record, epitaph, or cassette data, `colab.list_runtimes` returns only `{name, accelerator, state}`, and `colab.upload` / `colab.download` call `get_runtime` internally over HTTPS (`redirects(0)`) and discard the token in memory.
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
| `colab.list_runtimes` | read | List active Colab runtimes returning only `{name, accelerator, state}` (`{runtimes}`), never `connectionInfo` or proxy tokens. |
| `colab.acquire_runtime` | write | Create a Colab runtime with bounded retries on `DEADLINE_EXCEEDED`/`FAILED_PRECONDITION` and optional fallback accelerator (`{state, runtime, accelerator, attempts}`). |
| `colab.upload` | write | Upload a file (≤ 50 MiB) from `upload_root` to `{proxy}/api/contents/{remote_path}` as base64 JSON, keeping the proxy token internal (`{remote_path, bytes, sha256}`). |
| `colab.download` | write | Download a file (≤ 50 MiB) from `{proxy}/files/{remote_path}` into `download_root` atomically, keeping the proxy token internal (`{local_path, bytes, sha256, found}`). |
| `colab.execute_wait` | write | Execute code in a Colab session, reattaching with the same `executionId` on `DEADLINE_EXCEEDED` until done (`{state, output, truncated, duration_ms, attempts}`). |

## Prices

Colab runtimes use compute units. Declare a price for `colab.acquire_runtime` under `costs:` so cost ceilings and spending pools count it; see [Priced operations](../schools/abjuration/pools.md#priced-operations).

## Grant scope keys

- **Unscoped:** grants carry empty `on` and `into`. Local filesystem boundaries are enforced by `colab.upload_root` and `colab.download_root` in `config.yaml`.

```bash
summonr allow colab-job --from colab --all
```

## Held-write binding

- **Unbound (`colab.acquire_runtime`, `colab.upload`, `colab.download`, `colab.execute_wait`):** no target-digest binding adapter; holding these writes requires `unbound: true`. (Do not hold `colab.acquire_runtime` in a ritual with `finally`, as a held write pauses the run before the runtime exists.)
