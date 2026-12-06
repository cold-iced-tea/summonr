# `trial` reagent

Runs a configured repository's `test` command (from `repos.<name>.test` in `config.yaml`) in its main checkout or a listed worktree, returning `{passed, code, tail}` (tail bounded to 900 bytes of stderr + stdout). If the command outlives the run's time limit, its process group is killed and it is reported as not passed.

Child processes clear the host environment and inherit only a minimal non-secret baseline (`PATH`, `HOME`, `LANG`, `TERM`, `TMPDIR`, `USER`, `XDG_*`). Ambient credentials (`GH_TOKEN`, AWS keys, `SSH_AUTH_SOCK`, etc.) are not passed unless explicitly listed in `repos.<name>.test_env`.

## Operations

| Operation | Effect | Purpose |
| --- | --- | --- |
| `trial.run` | exec | Run the repository's configured test command in its main checkout or a listed worktree. |

## Effect `exec` restrictions

Because `trial.run` executes repository code (which an agent or untrusted branch may have modified), its effect is **`exec`** rather than `read`:

- **Simulation and replay refuse `trial.run`** with `not simulated: exec effect`—a dry run never executes repository test code.
- **Shared jobs reject `trial.run`.**
- When RBAC applies, `trial.run` requires write-level reagent permission.

## Grant scope keys

- Required `on`: `on: {repo: NAME}` (matching a configured repository).
- Destination `into`: must be empty.

```bash
summonr allow land-branch --from trial --select run --on repo=summonr
```

## Held-write binding

Not applicable (`trial.run` has effect `exec`, not `write`).

Next: [MCP reagents](mcp.md) · See [Alchemy, the craft of testing and refining](../schools/alchemy/index.md).
