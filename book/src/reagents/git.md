# `git` reagent

Scoped Git operations over repositories declared under `repos:` in `config.yaml`. Commands run directly without a shell, with timeouts and process-group cleanup.

Child processes clear the host environment and inherit only a minimal non-secret baseline (`PATH`, `HOME`, `LANG`, `TERM`, `TMPDIR`, `USER`, `XDG_*`). If `git push` or `git fetch` needs `ssh-agent` (`SSH_AUTH_SOCK`) or a credential-helper environment variable, allowlist it explicitly in `config.yaml` (Summonr's own sensitive variables remain refused):

```yaml
git_env: [SSH_AUTH_SOCK]
```

Optional per-repository keys under `repos.<name>`:
- `worktree_root`: an existing absolute directory where `git.worktree_add` creates worktrees (`<worktree_root>/<branch-slug>`) instead of beside the main checkout (preserves setgid group ownership on shared `2770` directories).
- `disposable`: explicit list of ignored build-output paths (for example `[book/build, target]`) that `git.cleanup_plan` and `git.remove_worktree` treat as safe to delete when removing a merged worktree. Default is empty; any other ignored file keeps the worktree.

## Operations

| Operation | Effect | Purpose |
| --- | --- | --- |
| `git.repos` | read | The configured repository names. |
| `git.info` | read | A repository's trunk branch and remote name. |
| `git.status` | read | Branch and uncommitted changes of the main checkout or a listed worktree. |
| `git.log` | read | Recent commits from HEAD as `[{id, author, subject, kind, files}]`: up to 30 from the last seven days by default (`since` takes a Git date expression; at most 100). |
| `git.ahead_behind` | read | Commits only in `from` (`ahead`) and only in `to` (`behind`). |
| `git.merged` | read | Whether a branch is fully contained in the trunk. |
| `git.head` | read | The commit a local ref points at. |
| `git.remote_head` | read | The commit a branch points at on the remote. |
| `git.worktrees` | read | Worktrees with their branch, head, and whether they are clean. |
| `git.branches` | read | Local branches, merged into the trunk or not, and the current one. |
| `git.worktree_for` | read | The worktree a branch is checked out in, if any, and whether it is clean. |
| `git.branch_exists` | read | Whether a local branch exists. |
| `git.cleanup_plan` | read | Which worktrees and branches are merged and clean enough to remove, and why others stay. |
| `git.fetch` | read | Update remote-tracking refs; changes no local branch or file. |
| `git.merge_ff` | write | Fast-forward the trunk to a branch in a clean main checkout; nothing else. |
| `git.push` | write | Push one branch to the remote, never forced (disables automatic tag and submodule pushes). |
| `git.delete_branch` | write | Delete a branch fully merged into the trunk. |
| `git.delete_remote_branch` | write | Delete a remote branch fully merged into the remote trunk. |
| `git.remove_worktree` | write | Remove a clean, listed worktree. |
| `git.worktree_add` | write | Create a branch at an up-to-date trunk in a new worktree beside the main checkout. |
| `git.commit` | write | Commit everything in a branch's own worktree, refusing secrets and large files. A held commit commits exactly the staged tree that was reviewed (see below). |
| `git.hash_paths` | read | SHA-256 content hashes and combined digest of relative paths in a checkout or listed worktree; refuses symlinks, `..`, and `.git`. |
| `git.diff` | read | Bounded unified diff (256 KiB cap) and changed file list of a branch relative to a base ref (default: trunk). |
| `git.apply_patch` | idempotent write | Apply a unified patch in a branch worktree with `git apply --index`, querying `git apply --numstat -z` and `--summary` first, cross-checking git's path set against `data.inspect_patch`, and refusing trunk, absolute paths, `..`, `.git`, non-regular file modes, and any patch touching an existing symlink or gitlink (including via rename or copy) in the index (`git ls-files -s`) or on disk. |

## Grant scope keys

- `on: {repo: NAME}` (matching a repository name configured in `config.yaml`). `git.repos` requires no `repo` scope.
- `into`: empty.

```bash
summonr allow land-branch --from git --select status,ahead_behind,merge_ff,push --on repo=summonr
```

## Held-write binding

- **Bound (`git.push`):** bound to the reviewed branch's commit SHA at hold time and re-checked at permit time.
- **Bound (`git.merge_ff`):** bound to the exact commit range: the trunk's SHA and the source branch's SHA at hold time. At permit time both are re-checked; if the trunk was rewound, advanced, or the source moved, the petition is `stale` and nothing merges. Petitions filed before this binding recorded only the source SHA; they no longer match and are refused as `stale`, so hold the merge again.
- **Bound (`git.commit`):** bound to the branch's head commit and the tree staged in its worktree's index when the petition is filed. There must be staged changes to review. At permit time the head and staged tree are read again under the index lock; if either changed, the write is refused. Permitted, it commits exactly that staged tree on that head (unstaged changes are left alone), and it refuses a worktree with executable `pre-commit`, `prepare-commit-msg`, `commit-msg` or `post-commit` hooks rather than bypass them.
- **Unbound (`git.delete_branch`, `git.delete_remote_branch`, `git.remove_worktree`, `git.worktree_add`, `git.apply_patch`):** no target-digest binding adapter; holding these writes requires explicit `unbound: true` on the step.
