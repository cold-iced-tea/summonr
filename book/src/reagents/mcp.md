# MCP reagents

Owner-configured external stdio MCP (Model Context Protocol) servers declared under `mcp_reagents:` in `config.yaml`. For each tool call, Summonr spawns the configured binary directly (never via a shell) in its own process group, performs the JSON-RPC 2.0 handshake, invokes the single tool with a wall-clock timeout and 4 MiB line cap, and kills the process group on drop or timeout.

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

---

*Replaces `reference/mcp-reagents.md`.*
