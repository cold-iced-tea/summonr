# 11 · Herd Verify

`herd-verify` turns Herd's verification step into a deterministic, read-only Summonr ritual that produces a recorded receipt (`epitaph`) for a check run.

Given two inputs:

- `repo` — a repository name configured under `repos:` in `config.yaml`
- `check` — a read-only command name configured under `commands:` in `config.yaml` (never a shell string)

`herd-verify` inspects uncommitted and untracked changes via `git.status`, verifies that `check` is a configured `read` command via `cmd.list`, runs it via `cmd.read`, and returns:

```json
{
  "passed": true,
  "exit": 0,
  "tail": "",
  "changed": ["src/example.py"]
}
```

- **No model, no writes:** `essence.requests` is `0`, `model_sites` is empty, and every tool call is `read` or `pure`.
- **Nonzero exits return data:** a failing check command returns `{passed: false, exit: <code>, tail: <end of output>, changed: [...]}` instead of failing the run.
- **Unknown or write commands are refused:** an unconfigured command name, shell string, or `effect: write` command fails the run before executing anything.

## Setup

Test in an isolated `SUMMONR_HOME` so you do not touch your live core:

```bash
export SUMMONR_HOME="$(mktemp -d)"
mkdir -p "$SUMMONR_HOME/config"
```

1. Copy [`config.example.yaml`](config.example.yaml) to `$SUMMONR_HOME/config/config.yaml` and point `repos.<name>.path` and `commands.<check>.cwd` at your repository. Setting `allow_nonzero: true` on check commands is recommended so `cmd.read` returns structured `{passed, code, tail}` directly (commands without `allow_nonzero: true` are also handled; see [Limits](#limits)).
2. Inscribe the ritual and grant it `git` and `cmd` access:

```bash
summonr inscribe examples/11-herd/herd-verify.yaml
summonr allow herd-verify --from git --all
summonr allow herd-verify --from cmd --all
```

(To narrow grants instead of `--all`, grant `git` `status` on a specific `--on repo=NAME` and `cmd` `list` plus `read` on `--on command=CHECK`.)

3. Run the drill and live invocations:

```bash
summonr drill herd-verify --against examples/11-herd/herd-verify.drill.yaml --json
summonr run herd-verify --arg repo=my-repo --arg check=pytest-unit --wait --json
```

4. Stop the temporary core when finished:

```bash
summonr core stop
```

## Limits

Things Herd's verify contract wanted that Summonr language v1 and its shipped reagents could not express directly without changing Rust:

1. **`cmd.read` fails on nonzero exit unless `allow_nonzero: true` is set in `config.yaml`.** Unlike `trial.run`, `cmd.read` defaults to `allow_nonzero: false`, turning a nonzero exit into `Fail::Failed("cmd <name> (exit <code>): <tail>")`. Step `fallback:` branches do not receive the failed step's error message. To still return `{passed: false, exit, tail}` when an owner omits `allow_nonzero: true`, `herd-verify` runs `cmd.read` inside a single-item `each` (`on_failure: continue`) and parses `entry.error`. This works, but depends on `cmd.read`'s error string format (`cmd <name> (exit <code>): <report>`). Setting `allow_nonzero: true` in `config.yaml` avoids that fallback path.
2. **Command `cwd` is static per command entry, not tied to `repo`.** `cmd.read` takes `{command, params?}` and always runs in `commands.<name>.cwd`; it cannot inherit `repos.<repo>.path` dynamically. (`trial.run` does bind to `repo`, but only allows a single `test` command per repository.) Owners must keep each check command's `cwd` aligned with its `repo` entry.
3. **Different tail truncation across paths.** With `allow_nonzero: true`, `cmd.read` returns the last 30 lines of concatenated stdout and stderr; without it, the error-string path carries `trial`'s 900-byte bounded stderr/stdout tail report.
4. **No pre/post dirty-tree delta inside `git.status`.** `git.status` reports all currently uncommitted and untracked paths in the repository, not only paths modified since a pre-task snapshot.
5. **No inline tool stubs in `.drill.yaml`.** `summonr drill` can script `model` steps inline or replay tool traffic from a separate `cassette` file, but cannot stub `git`/`cmd` results inline in the drill file. A standalone drill file with no fixture cassettes can therefore only assert refusal cases (`outcome: failed`, zero model calls, zero writes) portably across arbitrary `config.yaml` setups; live pass/fail cases must be run against configured `repos:` and `commands:` (or recorded cassettes).
