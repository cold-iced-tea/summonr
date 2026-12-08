# MCP reference

`summonr mcp` exposes saved **rituals** and inspection tools over the Model Context Protocol (MCP) to AI clients such as Claude Code, Codex, and Gemini.

## Transports and identity

- **Named familiar over stdio (recommended):**
  ```bash
  summonr mcp --name herald
  ```
  Loads `herald`'s Ed25519 private key from `$SUMMONR_HOME/config/familiars/herald.key`, signs every RPC to the local **core**, and exposes only the rituals, pacts, and provider probes explicitly allowed for `herald`.
- **Owner stdio:** `summonr mcp` (without `--name`) connects as the local core owner—it can access **all** saved rituals, **all** pacts, and `attune_provider` without per-familiar allowlists. Always pass `--name <familiar>` in agent configs unless you intentionally want owner-level MCP access. (Even in owner stdio mode, MCP exposes no tools to issue grants, permit petitions, or accept proposals.)
- **Streamable HTTP:** `summonr mcp http` serves MCP over HTTP using `$SUMMONR_HOME/config/mcp_token` (or OAuth 2.1 Bearer JWTs when `mcp_auth` is configured in [Configuration and providers](../runtime/config.md)). Anonymous Streamable HTTP sessions cannot call `attune_provider` or pact tools.

## Built-in MCP tools

In addition to one dynamic `ritual_<name>` shortcut tool per allowed ritual, Summonr exposes 20 built-in MCP tools:

| Tool | Access & purpose |
| --- | --- |
| `list_rituals` | List allowed saved rituals with descriptions and input names. |
| `describe_ritual` | Show one ritual's contract: typed inputs, return shape, mana limits, effects, and grant status. |
| `preview_ritual` | Validate inputs and rehearse a run without executing anything. |
| `run_ritual` | Run a saved ritual (waits up to `wait_seconds`, default 60, max 300) and return the result or `run_id`. |
| `simulate_ritual` | Run a saved ritual with all writes simulated (never performed or held). |
| `record_ritual` | Run a saved ritual and record model/tool calls into a named core-managed cassette. |
| `replay_ritual` | Replay a saved ritual offline from a recorded named cassette (all writes simulated). |
| `check_run` | Get a run's state and result, optionally waiting up to `wait_seconds`. Accepts a full `run_id` or a unique prefix of at least 8 hex characters (with or without `s-`) among runs visible to the caller. |
| `get_record` | Get a run's full record and bounded event trace (supports `result_offset` / `result_limit` and unique 8+ hex `run_id` prefixes). |
| `stop_run` | Ask a running ritual to stop; completed work is kept (accepts unique 8+ hex `run_id` prefixes). |
| `list_held_actions` | List held write petitions waiting for owner approval (read-only). |
| `list_fences` | List external-effect write guards for a run or recent runs (read-only). |
| `compile_ritual` | Validate and type-check an inline ritual definition offline without saving or reading host files. |
| `propose_ritual` | Submit an inline ritual definition (`{"definition": "<yaml>"}`) as a pending proposal for owner review. |
| `drill_ritual` | Run inline scripted drill cases without real model calls or live writes, against a saved ritual (`ritual`) or a draft (`definition`, a YAML or JSON string of at most 128 KiB). A draft drill is sealed: only scripted model answers and `data` operations; every other operation is refused. See [Drafts](../schools/alchemy/drills.md#drafts). |
| `attune_provider` | Probe a model's schema, seed, and output-cap behavior (familiars require `familiar allow NAME attuning PROVIDER`). |
| `list_pacts` | List pacts the familiar is allowed to call under (named familiars / owner only). |
| `describe_pact` | Inspect a pact's terms, pinned ritual, acceptance checks, and caller's calls. |
| `call_pact` | Invoke a pact's pinned ritual on the callee core. |
| `check_pact_call` | Get a pact call's state (`sent`, `delivered`, `awaiting_decision`, `settled`, `accepted`, `rejected`, `closed`). |

## Run results and mana meter

`run_ritual`, `check_run`, `simulate_ritual`, `record_ritual`, `replay_ritual`, and projected `ritual_<name>` tools include a structured `mana` summary alongside `usage` (following Freehand, arXiv:2612.02442):

```json
"mana": {
  "requests": {"used": 3, "limit": 10},
  "tokens": {"used": 1200, "limit": 50000},
  "cost": {"used": "$0.045", "limit": "$1.00"},
  "time": {"used_ms": 3500, "limit": "5m"}
}
```

Any limit not declared on the ritual is `null`.

## What MCP tools can never do

MCP exposes **no** tools to issue or confirm grants (`allow`), approve or deny held writes (`petition permit/deny`), accept proposals (`proposal accept`), manage operators/familiars, or record assay baselines. Those actions belong strictly to the human owner.
