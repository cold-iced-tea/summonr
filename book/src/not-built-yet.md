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
| **Cantrips** | Approved bounded fixes a familiar can apply on its own within a tight ceiling are not built yet. |
| Automated evidence-backed escalation proposals | Removing `hold: true` or tightening `mana` is done manually via edit + `inscribe --replace` + `allow --confirm`. Automated proposals backed by run/assay history are not built yet. |
| Communion and the owner inbox | Petitions, proposals, and summaries are inspected via CLI and desktop. A unified communion inbox for resident familiars is not built yet. |
| Live views as panels | Panels: the circle exists (`summonr-panels circle`); run anatomy, petitions, daemon domain, chain/witness, Qliphoth, and hall panels are not built yet. |

## Open runtime and verification boundaries

| Feature | State |
| --- | --- |
| Exact total-token ceilings on backends | Prompt tokens are known only after inference. Generation is capped and overruns stop dependent work, but one request can exceed the budget. Unknown usage fails closed. |
| External reads as write-target taint sources | The compile-time write-target ward blocks raw model output from reaching write targets. Values read from external files, logs, or HTTP responses are not treated as tainted sources in v1 (candidate for a v2 owner-declared trusted-read mark). |
| `model` approval floor (provenance-driven holds) | Grant approval floors support `always` and `never` in v1. A `model` floor that holds only when an argument depends on model output is planned with runtime provenance labels. |
| Per-ritual `data.*` size ceilings | `data.*` values are capped by owner-only `limits.data_bytes` in `config.yaml` (default 1 MiB, configurable between 64 KiB and 16 MiB). Rituals, `mana`, and familiars cannot raise it. |
| Server-side PR base precondition | Held GitHub merges check the base branch and available base SHA during approval; GitHub enforces head SHA on merge, so the base can still change between approval and merge. See [The `gh` reagent](reagents/gh.md). |
| Tombstones for deleted or pruned run rows | A missing run record is reported as `not_checkable` when its signed epitaph remains; local verification cannot distinguish intentional pruning from deletion. See [Audit log and evidence](schools/divination/audit-and-evidence.md). |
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
| Unified `principals` store, scope templates & RBAC removal (Principal Tree Phase 2) | Phase 1 routes every decision through one `Core::authorize` over today's stores. Replacing `operators`, `familiars.allowed`, `OperatorRole`, and the RBAC tables with one `principals` table and named scope templates is planned for Phase 2. |
| Owner-key channel (`core.owner_channel: key`) | In RBAC and org modes, unsigned `core.sock` keeps the signed-only front gate, so local-owner-only acts (`grant --confirm` for unwarded open targets, floor-lowering revokes) are not reachable over a signed owner key yet. Planned for Principal Tree Phase 2. |
| Sub-daemon facets and moons | Permanent (up to 3) and short-lived numbered sub-daemons strictly narrower than their parent's current rows are planned for Principal Tree Phase 2. |
| Daemons waiting on their own runs over `agent.sock` | `summonr wait` polls `list`, which `agent.sock` currently refuses (`SIGNED_METHODS`), so daemons cannot wait on their own runs through the CLI over `agent.sock` yet. |
| Mid-run `familiar disallow` outside org mode | Outside org mode, revoking a familiar stops in-flight runs at the next op, model call, or held-write apply, while `familiar disallow` takes effect at the next run start (org-mode re-chartering already narrows in-flight runs). Re-checking the single-owner ritual list mid-run is planned for Principal Tree Phase 2. |
| Caller-side pact visibility before first call in org mode | In Active org mode, operators without `audit_*` cannot see caller-side pacts (`agreed_by` is `NULL`) via `pact_show`/`pact_history`/`pact_export` until they have calls on the pact (and `pact_history`/`pact_export` require all calls in the thread to be visible), failing closed as `not_found`. Per-principal caller-side pact ownership is planned for Principal Tree Phase 2. |

One deliberate architectural choice: the core uses OS threads and blocking I/O rather than an async runtime. The socket protocol does not depend on it.
