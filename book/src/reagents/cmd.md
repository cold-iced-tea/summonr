# `cmd` reagent

> *In a way fighting was just like using magic. You said the words, and they altered the universe. By merely speaking you could create damage and pain, cause tears to fall, drive people away, make yourself feel better, make your life worse.*
>
> — Lev Grossman, *The Magicians*

Scoped local commands declared by the owner under `commands:` in `config.yaml`. Commands run directly (`exec`, never through a shell) with validated parameter allowlists, leading-dash flag-injection defense, explicit `env` allowlists (with `env_optional` for names that may be unset), optional `stdin: PARAM`, per-command `timeout_ms` (up to `14400000` ms / 4 hours; larger values fail config load), and process-group cleanup.

## Environment

A command with neither `env` nor `env_optional` inherits the core's environment minus Summonr's secrets. Listing either makes the environment an allowlist: the command gets exactly the listed variables.

```yaml
commands:
  deploy-status:
    program: /usr/local/bin/deploy
    args: ["status"]
    cwd: /srv/app
    env: [HOME, PATH]                 # required: the command is refused if one is unset
    env_optional: [SSH_AUTH_SOCK]     # passed through when set, left out when not
```

- `env`: required names. If one is not set in the core's environment, the command fails without running.
- `env_optional`: names passed through only when set; an unset one is left out and the command still runs.
- A name may appear only once across both lists. Summonr's own credentials (API keys, key passphrase, configured token variables, git config injection) are refused in either list; in `env_optional` that refusal happens when `config.yaml` loads.
- The core keeps the environment it was started with; after changing a variable, run `summonr core restart`.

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

## Prices

A command that costs money can carry a declared price under `costs:` as `cmd:NAME`; see [Priced operations](../schools/abjuration/pools.md#priced-operations).

## Held-write binding

- **Bound (`cmd.write` with `digest_command`):** if the command entry in `config.yaml` declares a read-only `digest_command`, Summonr runs that probe when holding the write and re-runs it right before executing on permit. If the digest changed, the petition is refused as `stale` (exit 5).
- **Unbound (`cmd.write` without `digest_command`):** holding the write requires explicit `unbound: true` on the step.

Next: [`sight`](sight.md) · See [Authority model](../schools/abjuration/authority.md).
