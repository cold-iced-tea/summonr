# 3. Have your agent write one

> *You taught me language; and my profit on't*<br>
> *Is, I know how to curse.*
>
> — William Shakespeare, *The Tempest*

Now let your agent build a ritual for you—without giving it the authority to grant itself anything. A **familiar** is a named agent identity with its own Ed25519 keypair. When an AI agent connects over MCP (Model Context Protocol) as a familiar, Summonr signs every request with that familiar's key, verifies the signature in the **core**, and exposes only the rituals **you** allowed for it. Your agent can draft a new ritual via `propose_ritual`, which waits in your proposal queue until you inspect and accept it—and accepted proposals start with **zero grants**.

> **Warning — same-user agents with shell access:** The local core authenticates local Unix socket callers (`core.sock`, mode `0600`) by OS user credentials. **An agent with a shell running as your OS user can talk directly to `core.sock` (or read key files) and act as you**, including running `summonr allow`, `summonr familiar allow`, or `summonr proposal accept`. Familiar bounds hold when the agent reaches Summonr **only through MCP (no shell)**, or runs as a **separate OS user** or inside a **sandbox/container**—see [Isolating your agent](../start/agent-isolation.md) for the setup steps.

## You do this yourself (first: create and allow the familiar)

Creating a familiar and deciding which rituals it may call are strictly owner actions—do not let an agent run them for you:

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

Connect your MCP client (for example Claude Code) as `herald`:

```bash
claude mcp add --scope user summonr -- summonr mcp --name herald
```

## Hand this to your agent

> Read [For agents](../start/for-agents.md) and [The `data` standard library](../language/data.md).
>
> 1. Over MCP (as familiar `herald`), call `list_rituals` and confirm that only `morning-brief` is exposed.
> 2. Call `propose_ritual` with `{"definition": "<yaml>"}` proposing a pure ritual `count-lines` (`language_version: 1`, `inputs: {text: {type: string}}`, `reagents: {data: {select: [split, count]}}`, `mana: {requests: 0, tool_calls: 4, time: 10s}`, returning `{count}`).
> 3. **Stop and hand me the proposal ID (`pr-…`). Do not run `summonr proposal accept` or `summonr familiar allow` yourself.**

## What `herald` actually sees over MCP

When `herald` calls MCP tools (verified on `summonr 0.3.0`), unallowed rituals are invisible (`not_found`, with the same answer as for a ritual that is not saved, naming the `summonr familiar allow` command that would make it usable), `list_rituals` returns only `morning-brief`, and `propose_ritual` queues a pending proposal. The MCP tool list has **no** `allow`, `petition permit`, or `proposal accept` tools (see [MCP reference](../cli-mcp/mcp.md)):

```json
// list_rituals
{"items":[{"description":"...","inputs":["..."],"name":"morning-brief"}]}

// run_ritual on an unallowed ritual (`other-ritual`)
{"error":"not_found","message":"no ritual `other-ritual` that familiar `herald` may use: it isn't saved, or `herald` isn't allowed to call it (the owner allows it with `summonr familiar allow herald other-ritual`)","retryable":false}

// propose_ritual (`count-lines`)
{"hash":"3d506689d1462f56133abda6d25b26a0c91e85d916ec272be5e6ee50aef7e89e","id":"pr-f8ea9f2704a8ef30bf6a316ba638826c","name":"count-lines","status":"pending"}
```

## You do this yourself (second: inspect and accept the proposal)

Inspect the deterministic review computed by the core, then accept (or reject) the proposal yourself:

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
  inputs:
    text:
      type: string
  language_version: 1
  mana:
    requests: 0
    time: 10s
    tool_calls: 4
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
mana: {requests: 0, tool_calls: 4, time: 10s}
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

Accepting a proposal inscribes `count-lines` with **zero grants** and does not add it to `herald`'s allowlist—granting scopes (`summonr allow`) and allowing the familiar (`summonr familiar allow`) remain separate owner decisions.

## Checkpoint

Verify that `herald` sees only `morning-brief` over MCP, its `count-lines` proposal stayed `pending` until *you* accepted it, and `count-lines` was inscribed with zero grants.

Next, add a schema-checked model judgment with `abstain_if` in [Chapter 4: Asking a model](04-asking-a-model.md).
