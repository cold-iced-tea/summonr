# Pacts

A **pact** (plain spelling: `contract`) is a standing agreement between two Summonr **cores** (daemons): a **caller** core sends bounded work to a **callee** core through a ritual both sides inspected and pinned in advance. Both sides hold the same signed hash-chained **thread** (`summonr-pact-v1`) of everything agreed, called, delivered, settled, and accepted, and either side can verify it offline.

## What both sides agree in the terms

- **Pinned ritual hash:** runs on the callee; if the callee's saved copy no longer matches that hash, calls are refused.
- **`fixed` vs. `inputs`:** `fixed` values are locked by the pact; `inputs` lists the only arguments a call may pass.
- **Ceilings:** per-call limits (`requests`, `tokens`, `time`, `tool_calls`), whole-pact totals (calls, total requests, total tokens), and a `deadline` for caller decisions.
- **Caller holds:** ritual write steps the caller's owner must *also* approve (optionally gated on a boolean computed by the ritual). Caller holds add to—never replace—callee holds; a `deny` from either side is final.
- **Acceptance:** `accept: owner` (default, decided by the caller's owner) or `accept: checks` (decided by the return schema and an optional caller-side acceptance ritual carried in the terms).
- **`expires`**, **`revises`** (superseding an earlier pact), and optional **`witnesses`** (third-party core public keys allowed to sync the thread).

## What stays local

- **Authority never crosses.** The callee executes under its own local grants narrowed to the pact; the caller's grants mean nothing on the callee.
- **The stricter budget wins.** Effective per-call limits are the minimum of the ritual's mana, the pact's per-call ceilings, and any tightening via `pact limit`.
- **Agents decide nothing.** A named **familiar** may call only under pacts its owner allowed (`familiar allow NAME pact P`) and sees only its own calls. Agreement, held actions, and acceptance belong to owners; anonymous MCP clients cannot use pacts.

## End-to-end call lifecycle and thread verification

1. The caller signs a `call` entry and sends it to the callee over `summonr listen`.
2. The callee runs the pinned ritual; held writes become petitions and the run finishes.
3. The callee signs a `delivery` entry (outcome, result, usage, held actions, and the run's **epitaph**) and pushes it to reachable caller/witness peers (`pact_post`, with caller polling as fallback). A delivery whose epitaph fails signature or hash verification freezes the pact.
4. Held actions are decided (caller holds appear in `summonr petition`), and the callee signs a `settle` entry—or expires the action on its own clock if the deadline passes.
5. Once all held actions settle, the caller runs checks and signs an `accept` or `reject` entry.

Every entry is anchored as a fingerprint into each core's own epitaph chain. Two conflicting entries signed by the same core on the same parent form a **fork**, which freezes the pact and fails `summonr verify` (exit `15`).

```bash
summonr pact history order-parts
summonr pact export order-parts thread.json
summonr verify thread.json          # verifies only against this core's key, pinned peers, or --key
```

## Commands and MCP tools

| Keyword form | Plain spelling | Effect |
| --- | --- | --- |
| `pact offer PEER FILE [as NAME]` | `contract offer …` | Send terms to a pinned peer |
| `pact fetch PEER` | `contract fetch PEER` | Fetch offers from a callee peer |
| `pact list` / `pact show P` | `contract list` / `show P` | List or inspect pacts, rituals, calls, warnings |
| `pact agree P` / `pact decline P [because T]` | same | Sign or refuse an offer |
| `pact call P given k=v… [wait]` | `contract call P --arg k=v` | Invoke the pact |
| `pact status P CALL [wait]` | same | Inspect a call's state and entries |
| `pact accept P CALL` / `reject P CALL [because T]` | same | Decide a delivery (`accept: owner`) |
| `pact history P` / `pact export P FILE` | same | Inspect or export the signed thread |
| `pact admit NAME key K` | `contract admit NAME --key K` | Callee: admit a counterparty core |
| `pact limit P k=v…` | same | Callee: tighten per-call ceilings |
| `pact end P [because T]` / `pact poll` | same | End a pact / sync now |
| `familiar allow NAME pact P` | `agent allow NAME --pact P` | Allow a familiar to call under a pact |

Familiar MCP tools: `list_pacts`, `describe_pact`, `call_pact`, `check_pact_call`.

## Limits

- **Transport encryption is opt-in:** configure `tls: {cert, key}` in `config.yaml` (or run over a private network); without TLS, payloads are signed and verified but sent over plain HTTP.
- **Execution happens on the callee:** its epitaph proves what its core recorded, not that its model backend was honest.
- **Two parties per pact:** multi-party workflows use separate pacts; witnesses prove existence of entries without seeing contents.

Next: [Reliquary](reliquary.md) · Back to [Conjuration, the art of calling helpers](index.md).

---

*Replaces `concepts/pacts.md` and `guides/pacts-three-devices.md`.*
