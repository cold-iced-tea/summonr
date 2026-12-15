# What is not built yet

> *“Look, your worship,” said Sancho; “what we see there are not giants but windmills.”*
>
> — Miguel de Cervantes, *Don Quixote*

Summonr implements one complete, end-to-end path through its design. The items below are **not built yet** (or are intentionally bounded), and the runtime rejects them rather than half-supporting them.

## Planned next (familiars, trust escalation, and budgets)

| Feature | State |
| --- | --- |
| Always-on familiar host & scheduled triggers | Familiars run today when invoked over CLI or MCP. A persistent resident familiar that wakes on cron/event triggers is not built yet. |
| Persistent familiar memory | Context is passed explicitly per run or snapshotted in a live session (`bind`). Cross-run auditable familiar memory is not built yet. |
| Autonomous escalation scheduling | Evidence-backed revision proposals and Model → Code crystallization proofs (`propose_ritual` with `revises_hash`, `summonr proposal submit --revises`) are built today when submitted by an agent or operator. Proactive core-scheduled proposal generation without a caller is not built yet. |
| Communion and the owner inbox | Petitions, proposals, and summaries are inspected via CLI and desktop. A unified communion inbox for resident familiars is not built yet. |
| Live views as panels | Panels: `circle`, `petitions` (petitions + proposals inbox), and `strand` (3D Strand of Fate run inspector) exist in `summonr-panels`; daemon domain, chain/witness, Qliphoth, and hall panels are not built yet. |

## Open runtime and verification boundaries

| Feature | State |
| --- | --- |
| Exact total-token ceilings on backends | Prompt tokens are known only after inference. Generation is capped and overruns stop dependent work, but one request can exceed the budget. Unknown usage fails closed. |
| External reads as write-target taint sources | The compile-time write-target ward blocks raw model output from reaching write targets. Values read from external files, logs, or HTTP responses are not treated as tainted sources in v1 (candidate for a v2 owner-declared trusted-read mark). |
| OS confinement for sandboxed drill commands | **Warning: a sandboxed drill only allows pure `data.*` and sandbox-confined `file.*` operations until OS-level confinement exists.** Running `cmd.*`, `trial.*`, `git.*`, and other external operations under OS confinement (bubblewrap or Landlock, tracked in `summonr-team briefs/sandbox-os-confinement.md`) is not built yet, so a `sandbox:` drill refuses every operation outside that allowlist rather than letting a subprocess write to the host. |
| Bounding a `cmd.write` inside a cloistered repo | A program's writes cannot be bounded by its arguments, `cwd`, `stdin`, or script, so whenever any configured repo's wards declare cloisters, every `cmd.write` crosses every cloister those repos declare and is held until an `apert` is open. In addition, any `cmd.write` whose `cwd` or token lies in a configured repo, whose program is an interpreter (`sh`, `bash`, `python*`, `node`, etc.), which takes `stdin`, or which passes whitespace scripts is held under built-in cloisters (even under `--hold never`). Per-command declared write paths are not built yet. |
| Per-ritual `data.*` size ceilings | `data.*` values are capped by owner-only `limits.data_bytes` in `config.yaml` (default 1 MiB, configurable between 64 KiB and 16 MiB). Rituals, `mana`, and familiars cannot raise it. |
| Server-side PR base precondition | Held GitHub merges check the base branch and available base SHA during approval; GitHub enforces head SHA on merge, so the base can still change between approval and merge. See [The `gh` reagent](reagents/gh.md). |
| Local detection of rollback and tail truncation | Detecting whole-database rollback or tail truncation requires an external anchor (`summonr chain mark`, peer `witness`, or RFC 3161 TSA). See [What Summonr does not claim](schools/abjuration/limits.md). |
| Attunement for other backend kinds | [Attune](schools/alchemy/attune.md) supports OpenAI-compatible and Ollama backends; Anthropic and `kind: command` providers do not expose this probe suite. |
| Shared jobs MCP tools & write support | [Shared jobs](schools/evocation/jobs.md) are compute-only and exposed over CLI/local RPC only (no MCP tools yet). |
| Org mode: remote client & external signer (Phase 2) | [Org charters](schools/abjuration/org-charters.md) currently use local key files (`SUMMONR_SIGNER`) over `core.sock`. Remote TLS operator envelopes and external signers are not built yet. |
| Org mode: requests & review routing (Phase 3) | Out-of-scope calls in org mode are refused rather than routed as approval requests; digest-signed approvals and `org requests` are not built yet. |
| Org mode: offline verification & revocation (Phase 4) | `signed_acts`, `org verify`, `org export`, signed revocations (`org revoke`), and `org recharter` are not built yet. |
| Org mode: attestation, signed settings, UI, IdP (Phase 5) | Hardware-token custody attestation, admin-signed `config.yaml`, desktop org screens, and OIDC/SCIM issuance are not built yet. |
| Binary `file.copy`, `file.move`, `file.write_bytes`, and `file.mkdir` | The `file` reagent writes bounded UTF-8 text (`file.write_text`, `file.append_jsonl`) and requires parent directories to exist beforehand. Binary file copies/moves and directory creation are not built yet. |
| `data.parse_yaml` | `data` includes `data.parse_json`, but not a pure YAML parser. |
| Native PDF text extraction and binary MIME-attachment parsing | `file.read_text` reads UTF-8 text and `sight.read_image` reads PNG/JPEG/WebP handles; extracting text from binary PDFs or base64 `.eml` attachments is not built yet. |
| Sub-daemon facets and moons | Permanent (up to 3) and short-lived numbered sub-daemons strictly narrower than their parent's current rows are planned for Principal Tree Phase 3. |
| Daemons waiting on their own runs over `agent.sock` | `summonr wait` polls `list`, which `agent.sock` currently refuses (`SIGNED_METHODS`), so daemons cannot wait on their own runs through the CLI over `agent.sock` yet. |
| Caller-side pact visibility before first call in org mode | In Active org mode, operators without `audit_*` cannot see caller-side pacts (`agreed_by` is `NULL`) via `pact_show`/`pact_history`/`pact_export` until they have calls on the pact (and `pact_history`/`pact_export` require all calls in the thread to be visible), failing closed as `not_found`. Per-principal caller-side pact ownership is planned for Principal Tree Phase 3. |
| Premises of conditions inside loops, child rituals and fallbacks | A top-level `assert`, `if` or `match` is a premise of later held writes: what it read is pinned. A condition inside a loop item, a child ritual or a fallback is not carried to the writes after it, nor is a direct `operation: data.assert`. The evidence ledger names what was read by bare step id, which cannot tell a child's or an iteration's step from another of the same name. |

One deliberate architectural choice: the core uses OS threads and blocking I/O rather than an async runtime. The socket protocol does not depend on it.
