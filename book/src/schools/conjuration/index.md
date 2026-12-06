# Conjuration, the art of calling helpers

> *Love consists of this: two solitudes that meet, protect and greet each other.*
>
> — Rainer Maria Rilke, *Letters to a Young Poet*

Conjuration is how Summonr gives work to bounded helpers—AI agents over MCP, interactive sessions, external tools, and other Summonr cores. Every helper gets an explicit identity and sees only the rituals and scopes you grant it.

## Built today

- **Familiars and MCP:** named Ed25519 agent identities (`summonr familiar new/allow`) connected over `summonr mcp --name NAME` ([Chapter 3: Have your agent write one](../../tutorial/03-your-agent-writes-one.md), [Chapter 10: Your first familiar](../../tutorial/10-your-first-familiar.md), [MCP reference](../../cli-mcp/mcp.md)).
- **[Possession](possession.md):** **possess**, to put an agent under a familiar's identity and limits (`summonr launch NAME -- CMD` / `summonr possess NAME -- CMD`, Linux separate OS user via `agent.sock`).
- **[Live sessions](sessions.md):** bounded interactive workspaces (`session`/`summon`, `soul`, SHA-256 `bind`, `imbue`, `bid`, `lethe`) that inscribe into saved rituals.
- **[Pacts](pacts.md):** cross-core contracts pinning a ritual hash, per-call and cumulative limits, and caller-held approvals between pinned peers (`summonr peer`).
- **[Reliquary](reliquary.md):** Ed25519-signed ritual packs with full child closure and zero-grant transfer.
- **External tool reagents:** owner-configured [MCP reagents](../../reagents/mcp.md) and SHA-256-pinned [WebAssembly (`wasm`) reagents](../../reagents/wasm.md).

## Next (not built yet)

- **Always-on assistant (design not yet settled), persistent familiar memory, recurring mana pool, and owner inbox** — see [What is not built yet](../../not-built-yet.md).
