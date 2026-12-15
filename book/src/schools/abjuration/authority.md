# Authority model

> *You become responsible, forever, for what you have tamed.*
>
> — Antoine de Saint-Exupéry, *The Little Prince*

Summonr enforces permissions in code—never in a model's prompt. Authority is **deny-by-default**, scoped to exact resources, bound to ritual content hashes, and optionally gated on per-action human approval.

## Principals and acts

Every request entering the core resolves once to a single canonical **principal** (`PrincipalId`), and every authority decision—entry-point RPCs, run starts, ritual saves, grant changes, runtime operations, model calls, host-path reads, and row visibility—passes through one gate, `Core::authorize(principal, act)`:

| Principal | Channel | Meaning |
| --- | --- | --- |
| `owner` | Unsigned `core.sock` from the core owner's OS UID | Full local owner authority. |
| `agent` | Unsigned `core.sock` declaring `caller: "agent"` (e.g. anonymous `summonr mcp`) | Self-attenuated agent: cannot override `user_only` inputs, record/replay cassettes, read host paths, manage grants, save rituals, or call pacts. |
| `familiar:NAME` | Signed frame with a familiar's key on `core.sock`, or mapped OS user on `agent.sock` | Identical principal and decisions on both channels; bounded by its allow-list (and signed charter in org mode). |
| `operator:NAME` | Signed frame with an operator's key on `core.sock` | Bounded by its role / RBAC reagent permissions (and signed charter in org mode). |
| `pact:NAME` | Signed frame from an admitted counterparty core, or callee pact run | Bounded to the pact's pinned ritual (and call tree), standing grants, ceilings, and the current scope of the principal that agreed the pact. |

Connection facts (UID, PID, socket) are recorded as audit context and are never used as identity. Runs persist `principal_id` (and `on_behalf` for continued work such as `revive`, `recast`, jobs, and rite stages) at start so every operation, model call, child ritual, and held-write apply checks the recorded principal's *current* authority—never borrowing another principal's scope.

Two layers of authority always apply together: what the **code** may do (standing grants bound to the ritual's content hash, with approval floors) and what the **principal** may do (`Act::Rpc`, `Act::Run`, `Act::Save`, `Act::Grant` / `Act::GrantStored`, `Act::Op`, `Act::Model`, `Act::Pact`, `Act::Attune`, `Act::ReadPath`, and `Act::See`). Neither layer can widen the other, and revoking a principal (or narrowing its charter) takes effect immediately at the next operation or held-write apply.

All authority decisions go through `Core::authorize` in `src/core/principal.rs`; `scripts/check_authority.py` enforces this in CI across `src/**/*.rs`, and new allowlist entries may be added only with a ledgered reason.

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

## Approval floors (`--hold` / `warded`)

Every write grant atom carries an **approval floor** (`hold: always | never`, themed spelling `warded always | never`) and an `open_targets` flag (`--targets open | closed`):

- **Default for new write grants:** `always`. Issuing a write grant without `--hold` (via `summonr allow`, permitting an `authority.grant` petition, or in org mode) starts with `hold: always`, so every write is held for approval until the owner lowers the floor.
- **Read and pure operations** cannot take a floor (`--hold always` is refused).
- **Strictest wins:** when multiple grant atoms cover an operation (including `under:` directory grants) or across grant intersections and child ritual calls, `always` beats `never`. No ritual text, revision, child ritual, or argument can lower a floor.
- **Changing floors:** raising the floor (`never` → `always`) of an existing grant atom is an attenuation and requires no owner presence (and chartered operators may raise floors in org mode). Adding any new grant (read or write), confirming `open_target` grants, lowering a floor (`always` → `never`), and setting `--targets open` all require owner presence (and the local owner in org mode), are refused to familiars, and floor changes write a `grant.floor` audit entry. Omitting `--hold` when re-granting an existing atom keeps its prior floor.
- **Revisions:** `summonr allow NAME --confirm` carries every grant's floor and `open_targets` over unchanged.

```bash
summonr allow tidy-note --from file --select write_text --on root=/home/me/notes                # defaults to hold=always
summonr allow tidy-note --from file --select write_text --on root=/home/me/notes --hold never   # lowers floor (needs presence)
summonr grant tidy-note from file selecting write_text on root=/home/me/notes warded always     # themed spelling
```

## Held writes (petitions) and target digests

Standing grants authorize a ritual to *attempt* a write; a write step is paused as a **petition** (an approval request waiting for the owner) whenever **any** of the following holds:

1. A covering grant atom's **approval floor** is `always` (`held_by: ["floor"]`).
2. The step's own `hold:` evaluates to `true` (`held_by: ["step"]`).
3. A pact caller's hold condition evaluates to `true` (`held_by: ["pact_caller"]`).

- Writes with `hold: never` on every covering grant, no step `hold: true`, and no pact caller hold execute immediately once granted.
- When a held write is filed, Summonr records the exact operation, full JSON arguments, why it was held (`held_by`), and a target digest (such as the file's SHA-256 or `missing`, or the Git `HEAD` and staged tree).
- A floored step on an operation that cannot record a target digest files an **unbound** petition regardless of the ritual's `unbound:` text.
- In a simulated run (`--simulate`), a floored step is recorded as `would_hold` and files no petition.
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

### Precedent writs and aspect digests

Owner petition decisions can also be recorded as **writs** (`state/writs/`) keyed by an `aspect_digest` (change-surface fingerprint) and optional `<ritual>:<operation>` threshold for deterministic precedent lookup (`writ_match`).

- **Value comparison:** compact `@aspect` digests (up to 150 UTF-8 bytes before trimming) are decoded via Marain and compared by full value equality so v0.3 and Marain-1 encodings of the same surface match without rewriting stored records; undecodable or over-cap strings fall back to exact trimmed raw comparison and never match a decoded key.
- **Disallowed characters:** aspect digests containing control, line/paragraph separator (`U+2028`/`U+2029`), BOM, zero-width, BiDi, or other invisible format characters are refused with `invalid_input` at both record and query time.
- **S7 redaction fails closed:** stored writ fields are S7-redacted on write and read. A digest touched by S7 redaction—or already containing `[REDACTED:S7]`—**never matches a precedent by aspect digest** (even for benign sigils that trigger an S7 pattern, such as `token:parse`), because S7 maps different secrets to the same placeholder and comparing redacted digests would conflate distinct surfaces. Threshold matching (`<ritual>:<operation>`) remains available when supplied.

## Write-target ward (confused-deputy check)

A standing grant bounds *which root, repo, or origin* a ritual may touch, but inside that scope a model-chosen filename, branch, or URL can still steer a write onto the wrong target. At compile time, Summonr refuses any write whose target argument depends on raw model output (directly or through operations, `each`, child ritual inputs, or model-dependent `if` branches). `hold: true` does not waive the check.

- **Endorsing a choice:** restrict the model's field to a literal `enum` in its output schema, pick from a literal list or map with `data.choose`, or validate a single lowercase filename segment with `data.name_segment` (`^[a-z0-9][a-z0-9._-]{0,63}$`, no `..`). Endorsed values may fill write targets, but still cannot drive `hold`.
- **Payload arguments:** content fields (`text`, `body`, `title`, `record`, `message`) are not targets and accept model output freely. `git.apply_patch`'s `patch` argument *is* a target because its file headers choose which files are modified, so a model-written patch requires `open_target: true` (`unwarded_target: true`) plus owner confirmation on `allow`. For HTTP writes (`post`, `put`, `patch`, `delete`), `url`, `auth`, and `headers` are targets and only `body` is payload. For config-declared MCP, Wasm, and `commands:` writes, omitting `targets:` treats every argument as a target by default; set `targets: [...]` (or `targets: []`) in `config.yaml` to identify target arguments. Note that MCP and Wasm tool schemas live outside `config.yaml`, so a typo in `targets:` (e.g. `targets: [pth]` instead of `path`) would silently treat the real target argument as payload; Summonr warns at compile/preview/proposal time if a configured target name is not among a step's arguments, and you should double-check `targets:` names against the tool's schema.
- **Explicit opt-out:** a step that genuinely requires a model-written target sets `open_target: true` (themed spelling `unwarded_target: true`). It is flagged in `preview` and `proposal show`, `summonr allow` refuses without `--confirm`, and at run time every grant atom covering the write must carry `--targets open` (`open_targets: true`, presence-gated and local-owner-only).

## Fences and composition bounds

- **Fences** prevent concurrent conflicting writes on the same resource across overlapping runs.
- **Child rituals** can never widen their parent's grants or escape their parent's **mana** (per-run budget) ceiling.
- **Familiars** (named Ed25519 agent identities) can call only the rituals and pacts explicitly allowed for them (`summonr familiar allow`) and can never issue grants, confirm hashes, or permit petitions over MCP.

> **Same-user shell boundary:** The local core authenticates Unix socket callers (`core.sock`, mode `0600`) by OS user credentials. An agent with a shell running as your OS user can talk directly to `core.sock` and act as you. Pair Summonr with MCP-only access (no shell), a separate OS user, or a container/sandbox when running shell-capable agents; see [Isolating your agent](../../start/agent-isolation.md).
