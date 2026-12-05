# 9. Familiars

A **familiar** is a named agent identity with its own Ed25519 keypair. When an AI agent connects over MCP (Model Context Protocol) as a familiar, Summonr signs every request with that familiar's key, verifies the signature in the **core** (daemon), and exposes only the rituals you explicitly allowed for it.

> **Warning — same-user agents with shell access:** The local core authenticates local Unix socket callers (`core.sock`, mode `0600`) by OS user credentials. **An agent with a shell running as your OS user can talk directly to `core.sock` (or read key files) and act as you**, including running `summonr allow` or `summonr petition permit`. Familiar bounds hold when the agent reaches Summonr **only through MCP (no shell)**, or runs as a **separate OS user** or inside a **sandbox/container** that cannot access `core.sock` or Summonr's config/state directories.

## Create a familiar and allow one ritual

Create a familiar named `herald` and allow it to call only `morning-brief`:

```console
$ summonr familiar new herald
* FAMILIAR · herald
  key        ed25519:F3nBI558CZknVrUoS14zK1pjY_dX7PqqE32qHyW-5NY
  fingerprint dfb3 0129 4708 2a01 55cd 8524 0008 883b d948 df74 f969 628c c111 346f 70e0 0319
  key file   /tmp/summonr-home/config/familiars/herald.key
It may call nothing yet: summonr familiar allow NAME RITUAL...

$ summonr familiar allow herald morning-brief
herald may call: ["morning-brief"]
```

Connect Claude Code (or any stdio MCP client) as `herald`:

```bash
claude mcp add --scope user summonr -- summonr mcp --name herald
```

The agent sees `morning-brief` as an MCP tool (`ritual_morning-brief` plus `run_ritual`, `preview_ritual`, `simulate_ritual`, `check_run`, `get_record`, `compile_ritual`, `drill_ritual`, and `propose_ritual`). It cannot inscribe rituals, grant permissions, raise mana, or approve held petitions.

## Reviewing a ritual proposed by a familiar

A familiar can draft a new ritual and submit it with `propose_ritual` over MCP. The proposal does not exist in your grimoire until you inspect and accept it from the owner's CLI.

After `herald` calls `propose_ritual` with a draft `count-lines` ritual, list, inspect, and accept it:

```console
$ summonr proposal list
* 1 PROPOSAL(S)
  pr-d3f8bc3390f7a43ec0f20d0f1e06a20d count-lines              pending    ebe3a38171beae5d838fcbcfcbf7ec6cc0d52829c56bbc7a02b80412ea16ed5d
               by familiar:herald · 0s ago

  review: summonr proposal show ID
  decide: summonr proposal accept ID   or   summonr proposal reject ID

$ summonr proposal show pr-d3f8bc3390f7a43ec0f20d0f1e06a20d
* PROPOSAL pr-d3f8bc3390f7a43ec0f20d0f1e06a20d
  name       count-lines
  hash       ebe3a38171beae5d838fcbcfcbf7ec6cc0d52829c56bbc7a02b80412ea16ed5d
  status     pending
  by         familiar:herald
  created    0s ago
* REVIEW · deterministic, computed by the core
  children: none
  effects:
    - {"determinism":"deterministic","effect":"pure","kind":"operation","notes":[],"step":"lines","what":"data.split"}
    - {"determinism":"deterministic","effect":"pure","kind":"operation","notes":[],"step":"n","what":"data.count"}
  essence:
    requests: 0
    time: 10s
    tool_calls: 4
  inputs:
    text:
      type: string
  language_version: 1
  max_depth: 3
  model: null
  output_schema: null
  reagents:
    data:
      select:
        - split
        - count
  requires: none
  return_types:
    count: integer
  settings: {}
  warnings: none
* DEFINITION · the proposed source; ⟦U+XXXX⟧ marks an escaped character
language_version: 1
ritual: count-lines
description: Count lines in a note.
inputs:
  text: {type: string}
reagents:
  data: {select: [split, count]}
essence: {requests: 0, tool_calls: 4, time: 10s}
steps:
  - id: lines
    operation: data.split
    arguments: {text: "${inputs.text}", separator: "\n"}
  - id: n
    operation: data.count
    arguments: {value: "${steps.lines.output}"}
return:
  count: "${steps.n.output}"

  accept: summonr proposal accept pr-d3f8bc3390f7a43ec0f20d0f1e06a20d
  reject: summonr proposal reject pr-d3f8bc3390f7a43ec0f20d0f1e06a20d

$ summonr proposal accept pr-d3f8bc3390f7a43ec0f20d0f1e06a20d
accepted pr-d3f8bc3390f7a43ec0f20d0f1e06a20d count-lines              accepted   ebe3a38171beae5d838fcbcfcbf7ec6cc0d52829c56bbc7a02b80412ea16ed5d as version 1
  Accepting inscribes the ritual; it holds no grants. Check them: summonr allow check
```

Accepting a proposal inscribes the ritual with **zero grants** and does not add it to `herald`'s allowlist—granting scopes (`summonr allow`) and allowing the familiar (`summonr familiar allow`) remain separate owner decisions.

---

*Replaces `examples/06-agents.md`.*
