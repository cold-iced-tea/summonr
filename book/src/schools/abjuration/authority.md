# Authority model

> *You become responsible, forever, for what you have tamed.*
>
> — Antoine de Saint-Exupéry, *The Little Prince*

Summonr enforces permissions in code—never in a model's prompt. Authority is **deny-by-default**, scoped to exact resources, bound to ritual content hashes, and optionally gated on per-action human approval.

## Standing grants (`summonr allow`)

Every non-pure **reagent** (scoped tool family: `file`, `http`, `git`, `gh`, `mail`, `cmd`, `sight`, `trial`, `mcp`, `wasm`) starts with zero permissions. To let a ritual call an operation, the owner issues a **grant** naming:

1. The **ritual** and its **content hash** (not just its name).
2. The **reagent** and specific **action(s)** (`--from file --select read_text`).
3. The **scope** (`--on root=/home/me/notes`, `--on host=api.example.com`, `--on repo=app`, etc.) and optional destination scope (`--into ...`).

```bash
summonr allow tidy-note --from file --select read_text --on root=/home/me/notes
summonr disallow tidy-note --from file --all --on root=/home/me/notes
```

When a ritual is edited and re-inscribed (`--replace`), its content hash changes and **all standing grants pause automatically** (`grants suspended`). Runs exit `4` (`not_authorized`) until the owner inspects the structural diff and confirms the new hash:

```bash
summonr allow tidy-note --confirm
summonr allow tidy-note --confirm --hash <NEW_HASH>
```

Removing a saved ritual with `summonr unsave NAME` (`efface`) withdraws its grants with it: all of them when every version goes, or those bound to the removed version's hash when one version goes and no other version shares that content. See [Removing saved rituals](../../cli-mcp/cli.md#removing-saved-rituals).

## Held writes (petitions) and target digests

Standing grants authorize a ritual to *attempt* a write; marking a write step `hold: true` pauses that write as a **petition** (an approval request waiting for the owner).

- Writes **without** `hold: true` execute immediately once granted.
- When a held write is filed, Summonr records the exact operation, full JSON arguments, and a target digest (such as the file's SHA-256 or `missing`, or the Git `HEAD` and staged tree).
- Running `summonr petition permit ID` re-checks both current grants and the target digest right before executing. If the target changed since review, approval is refused as **stale** (exit `5`).
- Running `summonr petition deny ID` discards the action permanently. Both `applied`, `stale`, and `denied` outcomes seal onto the receipt chain.

## Fences and composition bounds

- **Fences** prevent concurrent conflicting writes on the same resource across overlapping runs.
- **Child rituals** can never widen their parent's grants or escape their parent's **mana** (per-run budget) ceiling.
- **Familiars** (named Ed25519 agent identities) can call only the rituals and pacts explicitly allowed for them (`summonr familiar allow`) and can never issue grants, confirm hashes, or permit petitions over MCP.

> **Same-user shell boundary:** The local core authenticates Unix socket callers (`core.sock`, mode `0600`) by OS user credentials. An agent with a shell running as your OS user can talk directly to `core.sock` and act as you. Pair Summonr with MCP-only access (no shell), a separate OS user, or a container/sandbox when running shell-capable agents; see [Isolating your agent](../../start/agent-isolation.md).
