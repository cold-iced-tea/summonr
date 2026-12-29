# Security Policy

## Reporting a vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Report vulnerabilities privately through **GitHub Security Advisories**:
`https://github.com/cold-iced-tea/summonr/security/advisories/new`

Include:
- the Summonr version (`summonr --version`) and OS/architecture
- minimal reproduction steps or a ritual/config snippet
- what boundary was bypassed and the expected behavior

## Scope

### In scope (enforcement boundaries)
- Bypassing ritual **grants** (`allow`), scope checks (`on`/`into`/`--under`), or hash-bound grant suspension after `inscribe --replace`
- Executing a `hold: true` write without owner approval, or permitting a stale bound petition when the target changed
- Bypassing `file`/`sight` path confinement (`O_NOFOLLOW`, `..`, absolute paths, symlinks)
- Escaping `cmd` parameter allowlists, flag-injection checks, or child-process `env_clear()` secret isolation
- Exceeding per-run **mana** ceilings (`requests`, `tokens`, `cost`, `time`, `tool_calls`, `items`)
- Forging or tampering with Ed25519-signed **epitaphs**, `audit_log`, or offline bundles without `summonr verify` / `summonr audit verify` failing
- Familiar / MCP / operator-scope / org-charter privilege escalation

### Out of scope (not claimed as boundaries)
Summonr is explicit about what it does **not** enforce; see [What Summonr does not claim](book/src/schools/abjuration/limits.md) for the full list:
- **Same-user agents with shell access:** `core.sock` authenticates by OS user credentials. An agent running as your OS user with a shell can talk to `core.sock` directly; isolate the agent via MCP-only or a separate OS user/container ([Isolating your agent](book/src/start/agent-isolation.md)).
- **Model output bias:** Summonr enforces schemas, grants, holds, and mana outside the model, but cannot stop prompt injection from biasing free-form text a model writes.
- **Post-inference prompt token accounting:** generation is capped and overruns stop dependent steps, but providers report prompt token counts after inference, so one in-flight request can exceed `mana.tokens`.
- **Unisolated `trial.run` / `cmd` programs:** `trial.run` and configured `cmd` programs run as the core's OS user without an OS sandbox.
- **Whole-DB rollback or unanchored tail loss without external anchors:** detecting full SQLite rollback or loss of an unanchored tail requires `summonr chain mark`, peer `witness`, or RFC 3161 TSA.
- **Third-party audit:** Summonr has not undergone a third-party security audit or compliance certification.
