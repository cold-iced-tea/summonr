# The `git`, `gh` and `trial` reagents

All three act only on repositories listed under `repos:` in `config.yaml`, by name. Commands run without a shell, with prompts disabled and no input, and are stopped at the run's time limit. Branch and ref names must be plain (letters, digits, `.`, `_`, `/`, `-`; no `..`, `@{`, or trailing `/`, `.`, `.lock`).

## `git`

| Operation | Effect | Arguments | Output |
| --- | --- | --- | --- |
| `repos` | read | | configured repository names |
| `log` | read | `repo`, `since`? (Git date expression) | `[{id, author, subject, kind, files}]` from HEAD. Defaults to up to 30 commits from the last seven days. A custom window may contain up to 100 commits. |
| `info` | read | `repo` | `{trunk, remote}` |
| `status` | read | `repo`, `worktree`? | `{branch\|null, clean, summary, changed}` (untracked files count; `summary` is a short line for messages, at most 300 bytes) |
| `ahead_behind` | read | `repo`, `from`, `to` | `{ahead, behind}`: commits only in `from`, only in `to` |
| `merged` | read | `repo`, `branch` | `{merged}`: contained in the trunk |
| `head` | read | `repo`, `ref` | `{commit}` |
| `remote_head` | read | `repo`, `branch` | `{commit\|null}` on the remote |
| `worktrees` | read | `repo` | `[{path, branch, head, clean, main}]` |
| `worktree_for` | read | `repo`, `branch` | `{path\|null, clean, summary, changed}` |
| `branches` | read | `repo` | `[{name, merged, current}]` |
| `branch_exists` | read | `repo`, `branch` | `{exists}` |
| `cleanup_plan` | read | `repo` | worktrees and branches with `action` (`remove`/`keep`) and `reason` |
| `fetch` | read | `repo` | updates remote-tracking refs only |
| `merge_ff` | write | `repo`, `branch` | fast-forwards the trunk; refuses a dirty or off-trunk main checkout and any non-fast-forward |
| `push` | write | `repo`, `branch` | pushes one branch, never forced |
| `delete_branch` | write | `repo`, `branch` | merged branches only; never the trunk or a checked-out branch |
| `remove_worktree` | write | `repo`, `path` | clean, listed, non-main worktrees only |
| `worktree_add` | write | `repo`, `branch` | new branch at an up-to-date trunk, in `<main>-<branch>` beside the main checkout |
| `commit` | write | `repo`, `branch`, `message` | that branch's own worktree only; held commits use staged changes; refuses secrets, files over 5 MiB, empty commits |

Held pushes and fast-forward merges record the source branch's commit SHA. On approval, they check the branch head and use the reviewed commit SHA for the Git operation.

`git.push` disables automatic tag and submodule pushes. A `merge_ff` ends at the reviewed source SHA. If the trunk was rewound to an earlier ancestor while approval was pending, the fast-forward can include additional ancestor commits.

Stage the files you want reviewed before filing a held `git.commit`. The petition records HEAD and the staged tree. A changed HEAD or staged tree makes approval stale (exit 5). A successful approval commits the exact reviewed tree and leaves unstaged edits in the worktree. Repositories with executable commit hooks must use their normal Git commit workflow. A live `git.commit` stages the worktree.

## `gh`

| Operation | Effect | Arguments | Output |
| --- | --- | --- | --- |
| `pr_for` | read | `repo`, `branch` | `{url\|null}` of the open pull request |
| `pr_open` | write | `repo`, `branch`, `title`?, `body`? | the open pull request, or a new one into the trunk: `{url, existing}` |
| `pr_create` | write | `repo`, `branch`, `title`, `body` | `{url}` |
| `pr_merge` | write | `repo`, one of `number` or `branch` | `{url, number, head}` for the merged pull request |

Uses the `gh` program (set `gh:` in `config.yaml`) and its login.

A held `pr_merge` records the open pull request's URL, head SHA, base branch, and base SHA when available. Approval checks these values just before invoking the merge. GitHub CLI enforces the head SHA on the server. A base change after the approval check can still race the merge. Refile any pending `pr_merge` petition whose binding predates the base branch check. Fork pull requests are outside this operation's scope. [GitHub CLI merge reference](https://cli.github.com/manual/gh_pr_merge)

## `trial`

| Operation | Effect | Arguments | Output |
| --- | --- | --- | --- |
| `run` | exec | `repo`, `worktree`? | `{passed, code, tail}` from the repository's configured `test` command. The tail keeps at most 900 bytes from stderr and stdout |

Running repository code requires the standing `trial.run` grant and write-level reagent permission when RBAC applies. Shared jobs reject this effect. Simulation and replay refuse the step with `not simulated: exec effect`.

A test command that outlives the run's time limit is stopped and reported as not passed.
