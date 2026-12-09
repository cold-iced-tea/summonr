# Delegate (preview)

> *The bomb lives only as it is falling.*
>
> — Iain M. Banks, *Use of Weapons*

`rituals/team/delegate.yaml` is a zero-model ritual (`mana.requests: 0`) that delegates a bounded task to an untrusted worker, applies the returned patch in an isolated branch worktree, verifies that pinned check files were not modified, runs the verification check as a dedicated OS user, and computes a deterministic verdict in code.

> **Preview (stage 1):** This stage ships the `delegate` ritual, the local verification wrapper (`examples/team/worker-check`), and a local stub worker (`examples/team/stub-worker`) for offline testing. The remote Colab job script lands in stage 2.

## Flow

1. **Validate inputs.** Refuses any unknown `check.kind` (only `command` is supported in this stage) or unknown `gpu` (`T4`, `L4`, `V100`, `A100`, `H100`) before touching Git.
2. **Create worktree (`git.worktree_add`).** Creates the task branch from an up-to-date trunk under `repos.<name>.worktree_root`.
3. **Pin check files (`git.hash_paths`).** Records SHA-256 hashes and a combined digest of every path listed in `pinned` before launching the worker.
4. **Run the worker (`cmd.write` `colab-worker`).** Passes the brief on `stdin` and metadata (`repo`, `branch`, `commit`, `owned`, `gpu`, `time_limit`) as validated arguments. Decodes the final `SUMMONR-RESULT <base64 JSON>` line with `data.decode_result` under a 1 MiB size cap.
5. **Inspect and apply the patch (`data.inspect_patch`, `git.apply_patch`).** Queries `git apply --numstat -z` and `--summary` for git's exact touched path list (including `rename` and `copy` sources and destinations) and cross-checks it against `data.inspect_patch`, rejecting mismatches, absolute paths, `..`, `.git` paths, any file mode that isn't a regular file (symlinks and submodules in any octal spelling, such as `0120000`), and any patch that touches an existing symlink or gitlink in the git index or on disk before anything is written. Safe patches are applied with `git apply --index` (idempotent on retry), and scope checks include git's reported path list.
6. **Verify pinned files, scope, and check (`git.hash_paths`, `git.status`, `data.paths_outside`, `cmd.read` `worker-check`).** If any pinned file changed, `delegate` returns `check_tampered` without executing the check. Otherwise it runs `worker-check` as the configured worker OS user and computes the verdict in code.

## Return shape and verdicts

`delegate` returns:

```json
{
  "verdict": "verified | rejected | check_tampered | no_report | timed_out | blocked",
  "claim": { "...": "worker report object or null" },
  "check": { "passed": true, "tail": "..." },
  "out_of_scope": ["..."],
  "model": "...",
  "agent": "...",
  "gpu": "L4",
  "duration": 2,
  "colab_seconds": 1.5,
  "worker_exit": 0
}
```

A `rejected` verdict is a successful run (`outcome: returned`) with a negative verdict, never a failed run. Changed files outside `owned` are reported as `out_of_scope` warnings alongside the verdict.

## Configuration (`config.yaml`)

Configure a shared `worktree_root` for the repository, plus the `colab-worker` (`cmd.write`) and `worker-check` (`cmd.read`) commands. The worker OS user name is always passed from config (`--user`), never hard-coded in `worker-check`:

```yaml
repos:
  demo:
    path: /home/alice/Work/demo
    trunk: master
    remote: origin
    worktree_root: /srv/summonr-work/demo

commands:
  colab-worker:
    effect: write
    program: /home/alice/Work/summonr/examples/team/stub-worker
    cwd: /srv/summonr-work
    allow_nonzero: true
    timeout_ms: 14400000
    env: [SUMMONR_STUB_CASE]
    stdin: brief
    args:
      - --repo
      - "${repo}"
      - --branch
      - "${branch}"
      - --commit
      - "${commit}"
      - --owned
      - "${owned}"
      - --gpu
      - "${gpu}"
      - --time-limit
      - "${time_limit}"
    params:
      repo: {max_length: 128}
      branch: {max_length: 200}
      commit: {max_length: 64}
      owned: {max_length: 4096}
      gpu: {enum: [T4, L4, V100, A100, H100]}
      time_limit: {max_length: 16}
      brief: {max_length: 65536}

  worker-check:
    effect: read
    program: /home/alice/Work/summonr/examples/team/worker-check
    cwd: /srv/summonr-work
    allow_nonzero: true
    timeout_ms: 600000
    args:
      - --user
      - summonr-worker
      - --worktree
      - "${worktree}"
      - --check
      - "${check}"
    params:
      worktree: {max_length: 4096}
      check: {enum: [cargo-test, cargo-test-offline, check-offline]}
```

### Sudoers rule for `worker-check`

`worker-check` runs the check command with a cleared environment via `sudo -n -u <user> -- /usr/bin/env -i PATH=...`. Add one line to `/etc/sudoers.d/summonr` (matching [Possession](possession.md)):

```text
alice ALL=(summonr-worker) NOPASSWD: /usr/bin/env
```

If that rule is missing, `worker-check` fails immediately with exit `126` and prints the exact rule to add rather than mistaking a sudo refusal for a failing test.

## Inscribe and grant

```bash
summonr inscribe rituals/team/delegate.yaml
summonr allow delegate --from git --select worktree_add,hash_paths,apply_patch,status --on repo=demo
summonr allow delegate --from cmd --select write --on command=colab-worker
summonr allow delegate --from cmd --select read --on command=worker-check
```

## Testing locally with `stub-worker`

`examples/team/stub-worker` implements the same CLI and `SUMMONR-RESULT <base64 JSON>` contract as the future Colab worker. Set `SUMMONR_STUB_CASE` in the core's environment to exercise each verdict path offline:

| `SUMMONR_STUB_CASE` | Expected `verdict` | What it exercises |
| --- | --- | --- |
| `good` | `verified` | Clean patch passes the check |
| `bad` | `rejected` | Patch applies cleanly, check fails |
| `tamper` | `check_tampered` | Patch modifies a pinned check file |
| `noreport` | `no_report` | Worker emits no `SUMMONR-RESULT` line |
| `badpatch` | `rejected` | Patch fails `git apply --check --index` |
| `escape` | `rejected` | Patch attempts `../` and `.git/` writes (refused before writing) |
| `outofscope` | `verified` | Patch passes check and reports `out_of_scope` warnings |
| `blocked` | `blocked` | Worker report has `status: blocked` |
| `timeout` | `timed_out` | Worker exits `124` |

Next: [Possession: run any agent as a familiar](possession.md) · [`git` reagent](../../reagents/git.md) · [`cmd` reagent](../../reagents/cmd.md).
