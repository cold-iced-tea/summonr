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

### Correcting a denied answer (`emend`)

When a held write is wrong because the model's answer was wrong, deny it and say what the answer should have been:

```bash
summonr petition emend p-12 category=dining          # plain spelling: summonr approval correct p-12 category=dining
summonr petition emend p-12 p-13 p-14 category=dining  # the same correction on several petitions
summonr petition emend p-15 classify.category=travel   # name the step when the write depends on more than one
```

`emend` is a denial with a correction attached. Nothing is written. Each petition's status is `denied`, and it carries `correction: {step, fields, by, at}`. The correction is sealed onto the receipt chain with the denial, so changing, removing, or adding one later fails `summonr verify`. The audit row is `petition.emended`, and `summonr dataset export` adds `correction` to the petition's label.

- **What is corrected:** fields of the one model step the held write depends on, found with the same straight-line rule `dataset export` uses. If the write depends on several model steps, name one as `STEP.FIELD=VALUE`. If it depends on none, or the ritual is not straight-line, there is nothing to correct and `emend` is refused.
- **What is checked:** each field must be in that step's output schema, and the model's recorded output with the fields replaced must still match it, so an `enum` field takes only one of its values. A value is read as text when the schema accepts text there, otherwise as JSON (`confidence=3`).
- **Never corrected:** reasoning fields named `because`, `reason` or `basis`. A correction says what the answer is, not why.
- **Who:** only a pending petition, and only with the same authority as `deny`. Familiars cannot decide petitions, so a model can never correct its own answers. Every refusal decides nothing, for all the named petitions.

## Write-target ward (confused-deputy check)

A standing grant bounds *which root, repo, or origin* a ritual may touch, but inside that scope a model-chosen filename, branch, or URL can still steer a write onto the wrong target. At compile time, Summonr refuses any write whose target argument depends on raw model output (directly or through operations, `each`, child ritual inputs, or model-dependent `if` branches). `hold: true` does not waive the check.

- **Endorsing a choice:** restrict the model's field to a literal `enum` in its output schema, pick from a literal list or map with `data.choose`, or validate a single lowercase filename segment with `data.name_segment` (`^[a-z0-9][a-z0-9._-]{0,63}$`, no `..`). Endorsed values may fill write targets, but still cannot drive `hold`.
- **Payload arguments:** content fields (`text`, `body`, `title`, `record`, `message`) are not targets and accept model output freely. `git.apply_patch`'s `patch` argument *is* a target because its file headers choose which files are modified, so a model-written patch requires `open_target: true` (`unwarded_target: true`) plus owner confirmation on `allow`. For HTTP writes (`post`, `put`, `patch`, `delete`), `url`, `auth`, and `headers` are targets and only `body` is payload. For config-declared MCP, Wasm, and `commands:` writes, omitting `targets:` treats every argument as a target by default; set `targets: [...]` (or `targets: []`) in `config.yaml` to identify target arguments. Note that MCP and Wasm tool schemas live outside `config.yaml`, so a typo in `targets:` (e.g. `targets: [pth]` instead of `path`) would silently treat the real target argument as payload; Summonr warns at compile/preview/proposal time if a configured target name is not among a step's arguments, and you should double-check `targets:` names against the tool's schema.
- **Explicit opt-out:** a step that genuinely requires a model-written target sets `open_target: true` (themed spelling `unwarded_target: true`). It is flagged in `preview` and `proposal show`, and `summonr allow` refuses without `--confirm`.

## Fences and composition bounds

- **Fences** prevent concurrent conflicting writes on the same resource across overlapping runs.
- **Child rituals** can never widen their parent's grants or escape their parent's **mana** (per-run budget) ceiling.
- **Familiars** (named Ed25519 agent identities) can call only the rituals and pacts explicitly allowed for them (`summonr familiar allow`) and can never issue grants, confirm hashes, or permit petitions over MCP.

> **Same-user shell boundary:** The local core authenticates Unix socket callers (`core.sock`, mode `0600`) by OS user credentials. An agent with a shell running as your OS user can talk directly to `core.sock` and act as you. Pair Summonr with MCP-only access (no shell), a separate OS user, or a container/sandbox when running shell-capable agents; see [Isolating your agent](../../start/agent-isolation.md).
