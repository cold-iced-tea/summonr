# What is not built yet

Summonr implements one complete path through its design. These parts of the spec remain open or intentionally bounded, and the runtime rejects them rather than half-supporting them.

| Feature | State |
| --- | --- |
| Exact total-token ceilings on backends | Not possible: prompt tokens are known only after inference. Generation is capped and overruns stop dependent work, but one request can exceed the budget. Unknown usage fails closed. |
| Automatic context-window sizing | Summonr does not discover a model's context length or subtract the prompt from it. Owners can set a generation ceiling in [provider configuration](reference/config.md#http-model-providers). |
| Optional environment pass-through for scoped commands | Every name in a `cmd` command's `env` allowlist must be set in the core's environment. A command cannot request a variable only when it is present. Update Watch's scenario tests add fixture variables to a separate test configuration. |
| Per-operation petition expiration | `petition_ttl` applies globally. A ritual cannot set the lifetime of a single held operation. Update Watch binds its update petitions to the reviewed package snapshots. |
| Removing individual saved rituals | The CLI can withdraw a ritual's grants. It has no command to remove just that inscription from a shared core. |
| Attunement for other backend kinds | [Provider attunement](attune.md) supports OpenAI-compatible and Ollama backends. Anthropic, command, and built-in mock backends do not expose this probe suite. |

One deliberate deviation from the design: the core uses threads and blocking I/O rather than an async runtime. The socket protocol does not depend on it.

The [robustness roadmap](roadmap.md) lists the remaining boundaries: full reference typing, per-agent isolation, resource-version preconditions, maintained HTTP transport, broader adapters, and statistically stronger evaluation. None is implied by a passing mock test.
