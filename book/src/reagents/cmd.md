# `cmd` reagent

Scoped local commands declared by the owner under `commands:` in `config.yaml`. Commands run directly (`exec`, never through a shell) with validated parameter allowlists, leading-dash flag-injection defense, explicit `env` allowlists, optional `stdin: PARAM`, timeouts, and process-group cleanup.

## Operations

| Operation | Effect | Purpose |
| --- | --- | --- |
| `cmd.list` | read | List the configured command names, effects, and parameter names. |
| `cmd.read` | read | Run a configured read-only command (`effect: read`) with validated parameters; never uses a shell. |
| `cmd.write` | write | Run a configured write command (`effect: write`) with validated parameters; never uses a shell. |

## Grant scope keys

- `cmd.read`, `cmd.write`: `on: {command: NAME}` (matching a configured command name).
- `cmd.list`: requires no command scope.
- `into`: empty.

```bash
summonr allow update-watch --from cmd --select read --on command=uw-pending-repo
summonr allow update-watch --from cmd --select write --on command=run-update
```

## Held-write binding

- **Bound (`cmd.write` with `digest_command`):** if the command entry in `config.yaml` declares a read-only `digest_command`, Summonr runs that probe when holding the write and re-runs it right before executing on permit. If the digest changed, the petition is refused as `stale` (exit 5).
- **Unbound (`cmd.write` without `digest_command`):** holding the write requires explicit `unbound: true` on the step.

Next: [`sight`](sight.md) · See [Authority model](../schools/abjuration/authority.md).

---

*Replaces `cmd` sections of `guides/repositories.md` and `reference/config.md`.*
