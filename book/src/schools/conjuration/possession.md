# Possession: run any agent as a familiar

> *“I am a man possessed,” he groaned, “and without this devil-blade I carry I would not be a man at all.”*
>
> — Michael Moorcock, *Elric: The Stealer of Souls*

**Possess** means to put an agent CLI under a familiar's identity and limits. One command—`summonr launch NAME -- CMD` (or `summonr possess NAME -- CMD`)—runs any coding or terminal agent as that familiar's mapped OS user, with a cleared environment and `SUMMONR_SOCKET` pointing at the core's Linux `agent.sock`.

> **Linux only, separate OS user always:** Possession always runs the child as a separate OS user via `sudo -n -u USER -- env -i ...`. There is no same-user mode: a process running as your OS user can read your `core.sock` and key files directly, so running without OS user isolation provides no boundary. See [Isolating your agent](../../start/agent-isolation.md) for the one-time setup.

## Commands

| Plain (`launch`) | Ritual (`possess`) | What it does |
| --- | --- | --- |
| `summonr launch NAME -- CMD [ARGS...]` | `summonr possess NAME -- CMD [ARGS...]` | Launch `CMD` as `NAME`'s mapped OS user with cleared env and `SUMMONR_SOCKET=agent.sock`; returns `CMD`'s exit code |
| `summonr launch list [--json]` | `summonr possess list [returning json]` | List live and recent possessions (`po-…`), newest first |
| `summonr launch end ID [--json]` | `summonr possess end ID [returning json]` | Send `SIGTERM` to a live possession's process group and record its end |
| `summonr launch check [NAME] [--json]` | `summonr possess check [NAME] [returning json]` | Read-only setup doctor: check config, group, socket dir, core, user, `sudo`, binary, and isolation boundary (exit `15` on failure) |

Everything after `--` is passed verbatim to the agent CLI (never parsed as Summonr flags).

## What Summonr enforces on every possession

1. **Non-interactive `sudo -n`:** Summonr never prompts for a password. If no `NOPASSWD` sudoers rule exists, it refuses with exit `4` and prints the exact rule to add:
   ```text
   <owner> ALL=(<agent-user>) NOPASSWD: /usr/bin/env  # lets <owner> run any command as less-privileged user <agent-user>
   ```
   *(Allowing `/usr/bin/env` lets your owner account run any command as `<agent-user>`; that is acceptable because `<agent-user>` is a less-privileged account you own, and `summonr launch end` reuses the same rule to stop it.)*
2. **Cleared environment (`env -i`):** The child receives only `PATH`, `HOME` (the target user's home from passwd), `LANG`, `TERM`, `USER`, `SUMMONR_SOCKET`, plus any extra variable names explicitly listed in `agents.possession_env` in `config.yaml`. Ambient secrets (`GH_TOKEN`, AWS keys, `SSH_AUTH_SOCK`, etc.) and Summonr's own sensitive variables never reach the child.
3. **Kernel-authenticated MCP (`SUMMONR_SOCKET`):** `summonr mcp` honours `SUMMONR_SOCKET` automatically, so the agent connects to `agent.sock` with familiar-only authority and no private key file.
4. **Process lifecycle & audit records:** `sudo` relays `SIGINT` (Ctrl-C) and `SIGTERM` from the launching terminal to its child. `summonr launch end ID` checks that the recorded PID is still alive and owned by the target user, then signals its process group via `sudo -n -u <user> -- /usr/bin/env kill -TERM -- -<pgid>` (reusing the same sudoers rule rather than calling `kill` directly from the owner UID, which would fail with `EPERM`). Start and end (with exit code or signal) are recorded in the `possessions` table and `audit_log` (`possession.start`, `possession.end`). Multiple concurrent possessions of the same familiar get distinct `po-…` IDs.

## Example

```bash
# Verify your possession setup and OS boundary before launching
summonr launch check

# Run Claude Code as the `builder` familiar's OS user (`summonr-agent`)
summonr possess builder -- claude
# (plain spelling: summonr launch builder -- claude)

# Inspect live and recent possessions
summonr launch list

# Terminate a live possession by ID
summonr launch end po-7a8b9c...
```

Next: [Isolating your agent](../../start/agent-isolation.md) · [Live sessions](sessions.md) · [Configuration](../../runtime/config.md).
