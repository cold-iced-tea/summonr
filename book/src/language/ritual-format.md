# Ritual format

> *One cannot raise walls against what has been forgotten.*
>
> — R. Scott Bakker, *The Darkness That Comes Before*

A **ritual** is a versioned YAML or strict JSON document that declares inputs, capabilities, **mana** (per-run budget), ordered steps, cleanup, and a return shape. Unknown fields and duplicate keys are rejected at parse time.

## Top-level fields

| Field | Required | Meaning |
| --- | --- | --- |
| `language_version` | no (default `1`) | Ritual language version; currently must be `1`. |
| `ritual` | yes | Unique ritual name in the **grimoire** (local ritual store). |
| `description` | no | Plain summary shown in `describe_ritual`, `rehearse`, and MCP tool metadata. |
| `defs` / `$defs` | no | Named reusable schema fragments referenced via `{"$ref": "#/$defs/<name>"}`. |
| `inputs` | no | Map of typed input declarations (`type`, optional `default`, `min`, `max`, `schema`, `user_only`). |
| `bindings` | no | Local documents embedded and SHA-256 hashed at **inscribe** (save) time. |
| `model` | no | Default model ID (`ollama/<name>`, `openai/<name>`, `anthropic/<name>`, `<provider>/<name>`, or `mock/keyword` for offline testing only). |
| `settings` | no | Default model parameters (for example `temperature`, `seed`, `max_tokens`). |
| `reagents` | no | Map of **reagent** (tool family) names to `{select: [tool, ...]}`. Derived automatically from `requires` and `data.*` steps when omitted. |
| `requires` | no | Standing **grant** scopes the ritual needs (`{reagent, action, on?, into?}`). |
| `mana` | no | Per-run mana ceiling (`requests`, `tokens`, `cost`, `time`, `tool_calls`, `items`, `cleanup_time`). |
| `drift` | no | Drift policy (`on_mismatch: note \| warn \| refuse`). |
| `steps` | yes (non-empty) | Ordered list of steps to execute. |
| `finally` | no | Cleanup steps that run after `steps` end under any outcome (`returned`, `abstained`, `failed`, `invalid`, `exhausted`, `cancelled`). |
| `output_schema` | no | Schema checked statically and at run time against `return`. |
| `return` | no | Map of output field names to values or [templates](templates.md). |

## Step kinds

Every step is exactly one of five kinds. Mixing keys from two step kinds is a compile error. Every step except `if` requires a unique `id` in its scope.

### 1. `operation`

Calls one deterministic or external tool (`reagent.tool`):

```yaml
- id: save
  operation: file.write_text
  arguments: {root: /home/me/tidy, path: "${inputs.name}", text: "${steps.tidy.output.text}"}
  hold: true
  verify:
    observe: file.stat
    arguments: {root: /home/me/tidy, path: "${inputs.name}"}
    expect: {exists: true}
```

- **`hold`**: allowed only on write operations (`true`, `false`, or a boolean reference). **Compile-time taint check:** `hold` may not depend on model output—an untrusted model reply cannot disable an approval gate.
- **Write-target ward (`open_target` / `unwarded_target`)**: at compile time, a write operation's target arguments (such as `file` `root`/`path`, `git` `repo`/`branch`/`path` and `git.apply_patch`'s `patch`, `http` `url`/`auth`/`headers`, `mail` `message`/`folder`, `gh` `repo`/`number`/`branch`, or every argument of a config-declared MCP/Wasm/command write unless `targets:` is configured) may not depend on raw model output—even when `hold: true` is set. Endorse a model's choice with a schema `enum`, `data.choose` from a literal list or map in the ritual, `data.switch` with ritual-declared literal or untainted arms, or `data.name_segment` (`^[a-z0-9][a-z0-9._-]{0,63}$`, no `..`) once inside a literal path template; payload arguments (`text`, `body`, `title`, `record`) are unaffected. To explicitly opt out on one step (including for model-written `git.apply_patch` patches), set `open_target: true` (themed spelling `unwarded_target: true`): it is highlighted in `preview`, `contract`, and `proposal show`, and `summonr allow` requires owner `--confirm`.
- **`petition_ttl`**: optional, only on a step with `hold` (not `hold: false`). How long this step's petitions wait for a decision before they expire, in the same duration format as the global [`petition_ttl`](../runtime/config.md) (`ms`, `s`, `m`, `h`; greater than zero), for example `petition_ttl: "10m"`. It replaces the global value for this step. The global `petition_ttl` is the ceiling: a step value above it is a compile error, so a ritual can only shorten the owner's window, never lengthen it. With no global `petition_ttl`, petitions otherwise never expire and any step value is allowed.
- **`forecast`** (predicted-effects check): optional, only on a write. An `efference-forecast/1` object, its JSON text, or a `${...}` reference to either: `{schema_version: "efference-forecast/1", base: REV, files: [PATH, ...], invariants: [{kind: untouched, arg: PREFIX} | {kind: no_new_deps} | {kind: schema_unchanged}]}`. Parsing is strict: unknown or duplicate keys (also when they differ only in case), unknown invariant kinds, globs, absolute paths, `..`, and more than 64 files or 8 invariants are refused (exit 2). Paths must be safe labels (letters, digits and `. _ - / + @`). The forecast is sealed before the write is dispatched or held: the core signs its digest, records `efference.sealed`, and a held write's petition carries it, so the approval covers it. After the write, `scry residual` compares what changed with the sealed copy and the result (`clear`, `flagged`, `unknown`, or `none` for a write into a git work tree with no forecast) is recorded as `efference.residual` and shown on the petition or run. See [`efference`](../runtime/config.md) for the modes.
- **`unbound: true`**: required when holding a write operation that has no target digest binding adapter (such as `git.delete_branch`, `gh.pr_create`, MCP/wasm writes, or `cmd.write` without `digest_command`).
- **`verify`**: optional read-back check (`observe`, `arguments`, `expect`) run after a real write. A mismatch ends the item or run as `unverified`.

### 2. `model`

Asks a model for structured or text judgment in a fresh context:

```yaml
- id: classify
  model:
    name: ollama/qwen3:4b       # optional override; or use `one_of` + `choose`
    instructions: Classify the message.
    bind: [policy]              # optional embedded bindings
    prompt: "${inputs.text}"
    images: ["${steps.img.output}"]  # optional handles from sight.read_image
    schema:
      type: object
      additionalProperties: false
      required: [folder]
      properties: {folder: {type: string, enum: [Receipts, Action, abstain]}}
    schema_order: true          # optional (alias: `inscribed_order`); keep property order as written
    abstain_if: output.folder == "abstain"
```

- **`schema_order: true`** (themed alias **`inscribed_order: true`**): opt-in preservation of `schema` property order as written (including nested objects, arrays of objects, and inlined `$defs`/`$ref`). The order is recorded in the canonical ritual definition (so it is bound by the content hash) and preserved on the wire to providers (Ollama `format`, OpenAI-compatible `response_format`, prompt-mode schemas, and `kind: command` prompts). When omitted or `false`, canonicalization sorts keys alphabetically and existing hashes are unchanged.
- **`abstain_if`**: condition over `output.<field>`. When true (or [`unknown`](expressions.md#unknown)), marks the step `abstained`, withholds its output, and blocks downstream writes in that execution scope. See [what an abstention withholds](outcomes.md#what-an-abstention-withholds).
- **Compile-time `requests: 0` rule:** if the ritual's own `mana.requests` is `0`, any reachable `model` step—direct, inside `if`, `each`, `fallback`, `finally`, or a pinned child ritual—is refused at `compile` time.

### 3. `ritual` (child ritual)

Calls an inscribed ritual as a linked child summon (`ritual`, optional `version`, `arguments`). Child versions are pinned at inscription. A child inherits at most its parent's grants and spends from every ancestor's mana meter. Cycles and excessive nesting depth fail validation.

### 4. `each` (bounded loop)

Iterates over a list (`each: "item in steps.list.output"` or `"item in [...]"`), with optional `parallel: N`, `on_failure: stop | continue`, and `keep: [step_id, ...]` to retain only needed item outputs. When `on_failure: continue` is set and the loop's outputs flow into a `return:` field or mutating step, nothing is checked when the ritual is saved; the run enforces it. If any item is left out of `.values` (it failed, was invalid, or its write could not be verified), downstream writes depending on that loop are held (`held_by: ["partial_failure"]`). A run that only returns such a result is not stopped: its record carries a warning and the per-item counts, so return `${steps.<id>.counts}` when the caller must be able to tell. Depending on it includes control: once an `if`, `assert`, `match`, `data.switch`, a step's fallback, a child ritual or `finally` runs because of what the loop's failures were, every write after it in the same frame is held too. An item whose step ends `invalid` counts under `counts.invalid`, not `counts.failed`. A revived run cannot tell from its checkpoints whether an item had failed at some depth, so it holds the writes that follow its restored steps whenever the ritual contains such a loop. A child ritual whose `return` reads a partial failure passes that dependence to its caller, so the caller's later writes are held too; the one exception is a lone reference to a loop's own `counts` (or one field of it) with no `output_schema`, which reports what happened without deciding anything. A return refused on a partial failure puts `finally` behind it.

### 5. `if` (branch)

Evaluates a boolean [expression](expressions.md) and runs `then:` or optional `else:` steps. Steps in an untaken branch are recorded as `skipped` with `null` output.

A condition that reads the output of a step that abstained is neither true nor false: it is [`unknown`](expressions.md#unknown). An optional third branch handles that case:

```yaml
- id: route
  if: steps.classify.output.category == "refund"
  then: [...]
  else: [...]
  unknown: [...]   # classify abstained
```

A write inside `unknown:` is held for the owner. Without an `unknown:` branch the frame stops there, and `compile` refuses the ritual: add the branch, or decide the case in the condition with `if_unknown(..., false)` or `is_unknown(...)`. A test of `steps.classify.status` is never unknown.

### 6. `match` (multi-way literal branch)

```yaml
- match: steps.proposal.matter
  cases:
    ho-2026-014-kestrel-lease:
      - id: route
        operation: file.write_text
        arguments: { root: "${inputs.root}", path: "kestrel.txt", content: "..." }
  else:
    - fail: "unknown matter"
```

Evaluates a scalar [expression](expressions.md) (`string`, `boolean`, `number`, or `null`) and runs the matching literal entry in `cases:`, or the optional `else:` branch when no case matches. Steps in untaken branches are recorded as `skipped` with `null` output.

- Case keys must be static literals (templates like `${...}` are rejected at compile time).
- Because case keys are fixed in the ritual, a literal write target inside a `match` branch satisfies the compile-time write-target ward even when the `match` expression comes from a model step, while `hold: model` still holds any side effect whose branch selection depended on model output.
### Modifiers: `retry` and `fallback`

- **`retry: 1..5`**: retries a failing step up to `N` times, spending from the same mana ceiling.
- **`fallback:`**: non-empty list of steps that run if the step fails, producing a substitute output.

## Ergonomic shorthands

Normalized at parse time before hashing and validation:

- **References:** `$inputs.count` → `"${inputs.count}"`; `steps.<id>` and `steps.<id>.<field>` (except `output`, `status`, `kind`, `counts`) expand to `steps.<id>.output` / `steps.<id>.output.<field>`.
- **Assertions and failures:** `- assert: <expr>` (optional `message:`) and `- fail: <message>` desugar to `data.assert` steps; when triggered, they end the run (or `each` item) with outcome [`invalid`](outcomes.md) (exit `11`).
- **Compact schemas:** see [Schemas](schemas.md).
