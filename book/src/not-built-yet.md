# What is not built yet

Summonr implements one complete path through its design. These parts of the spec remain open or intentionally bounded, and the runtime rejects them rather than half-supporting them.

| Feature | State |
| --- | --- |
| Exact total-token ceilings on backends | Not possible: prompt tokens are known only after inference. Generation is capped and overruns stop dependent work, but one request can exceed the budget. Unknown usage fails closed. |
| Automatic context-window sizing | Summonr does not discover a model's context length or subtract the prompt from it. Owners can set a generation ceiling in [provider configuration](reference/config.md#http-model-providers). |
| Optional environment pass-through for scoped commands | Every name in a `cmd` command's `env` allowlist must be set in the core's environment. A command cannot request a variable only when it is present. Update Watch's scenario tests add fixture variables to a separate test configuration. |
| Per-operation petition expiration | `petition_ttl` applies globally. A ritual cannot set the lifetime of a single held operation. Update Watch binds its update petitions to the reviewed package snapshots. |
| Server-side PR base precondition | Held GitHub merges check the base branch and available base SHA during approval. GitHub enforces the head SHA during the merge, so the base can still change between approval and merge. See [Git and GitHub](reference/git.md#gh). |
| Fast-forward commit range binding | A held fast-forward merge binds the final source SHA. If the trunk is rewound to an earlier ancestor, the fast-forward can include additional commits. See [Git and GitHub](reference/git.md). |
| Atomic audit writes for other operations | Authority mutations covered by fix-first commit with their audit records. Configuration loads, audit exports, evidence pruning, and authentication or RBAC refusals still use standalone audit writes. |
| Tombstones for deleted or pruned run rows | A missing run record is reported as `not_checkable` when its signed epitaph remains. Local verification cannot distinguish intentional pruning from deletion. See [Epitaphs](concepts/epitaphs.md). |
| Local detection of database rollback and tail truncation | A locally consistent older copy can pass chain verification. Detecting rollback or tail truncation requires a previously retained chain head or other independent evidence. See [Audit trails](governance/audit-trails.md). |
| Removing individual saved rituals | The CLI can withdraw a ritual's grants. It has no command to remove just that inscription from a shared core. |
| Attunement for other backend kinds | [Provider attunement](attune.md) supports OpenAI-compatible and Ollama backends. Anthropic, command, and built-in mock backends do not expose this probe suite. |
| Org mode: remote client and external signer (Phase 2) | [Organization mode](concepts/organizations.md) currently supports local key files (`SUMMONR_SIGNER`) over the local Unix socket. Remote operator envelopes over TLS, master key pinning, and external signer commands (`gpg.program`-style) are not built yet. |
| Org mode: requests and review routing (Phase 3) | Out-of-scope calls in org mode are refused rather than filed as `authority.request` petitions routed to the nearest covering ancestor or designated reviewer. Digest-signed approvals, per-subtree `review` settings (`self`/`other`/`two`), and `org requests` are not built yet. |
| Org mode: offline verification and revocation (Phase 4) | Append-only `signed_acts`, `org verify`, `org export`, signed revocations (`org revoke`), and compromised-key subtree re-issuance (`org recharter`) are not built yet. |
| Org mode: attestation, signed settings, UI, IdP (Phase 5) | Hardware-token custody attestation, admin-signed `config.yaml`, desktop org screens, and OIDC/SCIM charter issuance are not built yet. |

One deliberate deviation from the design: the core uses threads and blocking I/O rather than an async runtime. The socket protocol does not depend on it.

The [robustness roadmap](roadmap.md) lists the remaining boundaries: full reference typing, per-agent isolation, resource-version preconditions, maintained HTTP transport, broader adapters, and statistically stronger evaluation. None is implied by a passing mock test.
