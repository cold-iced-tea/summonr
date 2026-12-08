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
| Recurring pools for tokens and requests | [Spending pools](schools/abjuration/pools.md) bound **cost** across runs (with `production`/`exploration` separation, expiry, kill switch, cost centers, and reported shadow costs). Standing cross-run pools for tokens, requests or time are not built yet. |
| **Cantrips** | Approved bounded fixes a familiar can apply on its own within a tight ceiling are not built yet. |
| Automated evidence-backed escalation proposals | Removing `hold: true` or tightening `mana` is done manually via edit + `inscribe --replace` + `allow --confirm`. Automated proposals backed by run/assay history are not built yet. |
| Communion and the owner inbox | Petitions, proposals, and summaries are inspected via CLI and desktop. A unified communion inbox for resident familiars is not built yet. |
| Live views as panels | Panels: the circle exists (`summonr-panels circle`); run anatomy, petitions, daemon domain, chain/witness, Qliphoth, and hall panels are not built yet. |

## Open runtime and verification boundaries

| Feature | State |
| --- | --- |
| Exact total-token ceilings on backends | Prompt tokens are known only after inference. Generation is capped and overruns stop dependent work, but one request can exceed the budget. Unknown usage fails closed. |
| Automatic context-window sizing | Summonr does not discover a model's context length or subtract the prompt from it. Owners can set `max_output_tokens` in [Configuration and providers](runtime/config.md#http-model-providers). |
| Optional environment pass-through for `cmd` | Every name in a `cmd` command's `env` allowlist must be set in the core's environment. |
| Per-operation petition expiration | `petition_ttl` applies globally; a ritual cannot set a per-step petition TTL. |
| Server-side PR base precondition | Held GitHub merges check the base branch and available base SHA during approval; GitHub enforces head SHA on merge, so the base can still change between approval and merge. See [The `gh` reagent](reagents/gh.md). |
| Fast-forward commit range binding | A held fast-forward merge binds the final source SHA; if trunk is rewound, the fast-forward can include extra commits. See [The `git` reagent](reagents/git.md). |
| Atomic audit writes for all operations | Authority mutations commit atomically with their audit rows; config loads, audit exports, evidence pruning, and auth/RBAC refusals still use standalone audit writes. |
| Tombstones for deleted or pruned run rows | A missing run record is reported as `not_checkable` when its signed epitaph remains; local verification cannot distinguish intentional pruning from deletion. See [Audit log and evidence](schools/divination/audit-and-evidence.md). |
| Local detection of rollback and tail truncation | Detecting whole-database rollback or tail truncation requires an external anchor (`summonr chain mark`, peer `witness`, or RFC 3161 TSA). See [What Summonr does not claim](schools/abjuration/limits.md). |
| Removing individual saved rituals | You can withdraw a ritual's grants (`disallow`), but there is no command to delete a single inscription from a shared core. |
| Attunement for other backend kinds | [Attune](schools/alchemy/attune.md) supports OpenAI-compatible and Ollama backends; Anthropic and `kind: command` providers do not expose this probe suite. |
| Shared jobs MCP tools & write support | [Shared jobs](schools/evocation/jobs.md) are compute-only and exposed over CLI/local RPC only (no MCP tools yet). |
| Org mode: remote client & external signer (Phase 2) | [Org charters](schools/abjuration/org-charters.md) currently use local key files (`SUMMONR_SIGNER`) over `core.sock`. Remote TLS operator envelopes and external signers are not built yet. |
| Org mode: requests & review routing (Phase 3) | Out-of-scope calls in org mode are refused rather than routed as approval requests; digest-signed approvals and `org requests` are not built yet. |
| Org mode: offline verification & revocation (Phase 4) | `signed_acts`, `org verify`, `org export`, signed revocations (`org revoke`), and `org recharter` are not built yet. |
| Org mode: attestation, signed settings, UI, IdP (Phase 5) | Hardware-token custody attestation, admin-signed `config.yaml`, desktop org screens, and OIDC/SCIM issuance are not built yet. |

One deliberate architectural choice: the core uses OS threads and blocking I/O rather than an async runtime. The socket protocol does not depend on it.
