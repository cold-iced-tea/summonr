# The core and its files

> *“Of the trail of ink there is no end,” Master Ultan told me. “Or so a wise man said. He lived long ago—what would he say if he could see us now? Another said, ‘A man will give his life to the turning over of a collection of books,’ but I would like to meet the man who could turn over this one, on any topic.”*
>
> — Gene Wolfe, *The Shadow of the Torturer*

Summonr is one binary playing two roles:

- **The core** (`summonr core`): a long-lived local background service that owns every **summon** (bounded execution), the SQLite database, grants, petitions, epitaphs, and connections to model backends.
- **Thin clients** (`run`, `petition`, `follow`, `mcp`, and the desktop client): talk to the core over a private local Unix socket (`core.sock`, mode `0600`) using length-prefixed JSON-RPC 2.0 frames.

`summonr compile` (keyword spelling: `validate`) is the offline exception: it parses and type-checks a ritual without starting the core.

## Why a separate core

> *King with Wings! Lord of all that work and are not seen, upon whose labours all else depends! Nnuuurrrr'c'c of the Insect Folk, I summon thee!*
>
> — Michael Moorcock, *Elric of Melniboné*

- **Closing a client never stops work.** Start a long batch, close the terminal, and reconnect later with `summonr list` (`circle`), `summonr follow ID` (`tail`), or `summonr wait ID` (`await`).
- **One source of truth.** The CLI, desktop client, and MCP agents all read and write through the same core.
- **Stored before observed.** Every event is committed to SQLite before any client sees it. Terminal status and its `summon.finished` audit-log row commit in the same transaction.
- **Fail-closed crash recovery.** The core acquires an exclusive lock (`core.lock`) before recovery. If the core dies while a summon is running, that summon is marked `interrupted` on the next start—never as `returned`.

## Lifecycle and model lifetime

- The core **starts automatically** on the first command that needs it.
- `summonr core` runs it in the foreground; `summonr core status`, `summonr core stop`, and `summonr core restart` inspect, stop, or reload it. When the core is the main process of a `systemd` service unit (`INVOCATION_ID` is set, the leaf cgroup is a `.service` unit other than `user@`, and its parent is PID 1 or the `systemd --user` manager), `summonr core status` reports the supervisor and unit name, and `summonr core stop` and `summonr core restart` refuse with the `systemctl` command to use instead so the core cannot escape supervision. When `INVOCATION_ID` or `NOTIFY_SOCKET` is set but those conditions do not hold (for example a non-service scope, `user@`, or a child shell inside another service), `core status` reports `unknown` and `core stop`/`core restart` proceed with a warning naming the unit. Auto-spawned cores clear `INVOCATION_ID` and `NOTIFY_SOCKET` so they never inherit a caller's systemd environment.
- **Admission cap:** the default active top-level run limit is `16` (`max_active_runs` in `config.yaml`); excess invocations receive `busy`.
- **Model lifetime:** within a batch or an assay series, models stay loaded. When the last active summon ends, the core asks stateful backends (such as Ollama) to unload the model; if other summons are still active, it leaves the model loaded and records `left loaded: N other summon(s) active`. Stateless HTTP endpoints record `not applicable (stateless HTTP backend)`.

## Where files live

With `SUMMONR_HOME` set, or `--home PATH` anywhere on the command line, everything lives under that directory:

| Path | Holds |
| --- | --- |
| `$SUMMONR_HOME/config/config.yaml` | Configuration ([Configuration and providers](config.md)) |
| `$SUMMONR_HOME/config/mcp_token` | Bearer token for `summonr mcp http` |
| `$SUMMONR_HOME/config/root.pub` | Optional Ed25519 root public key for offline-signed familiar grants (`familiar register-grant`) |
| `$SUMMONR_HOME/state/summonr.db` | SQLite database: rituals, grants, summons, events, petitions, epitaphs, baselines, jobs, rites, pacts |
| `$SUMMONR_HOME/state/writs/` | S7-redacted precedent writs for petition rulings ([Precedent writs and aspect digests](../schools/abjuration/authority.md#precedent-writs-and-aspect-digests)) |
| `$SUMMONR_HOME/state/core.log` | Core log |
| `$SUMMONR_HOME/state/core.lock` | Exclusive lifetime lock; never delete to bypass a live core |
| `$SUMMONR_HOME/run/core.sock` | Local Unix domain socket (mode `0600`) |

If the socket path would exceed the Unix socket path limit (~100 bytes), Summonr places it under `$XDG_RUNTIME_DIR/summonr-<hash>/`, keyed by the home path so two homes never share a core.

Without `SUMMONR_HOME`, XDG locations apply:

| What | Default path |
| --- | --- |
| Config | `$XDG_CONFIG_HOME/summonr` (`~/.config/summonr`) |
| State | `$XDG_STATE_HOME/summonr` (`~/.local/state/summonr`) |
| Socket | `$XDG_RUNTIME_DIR/summonr/core.sock` (or under the state directory if unset) |

There is no shared `/tmp` fallback for `core.sock`.
