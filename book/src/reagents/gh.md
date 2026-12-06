# `gh` reagent

Scoped GitHub pull-request operations backed by the `gh` CLI (configured via `gh:` in `config.yaml`), over configured repositories.

Child processes clear the host environment and inherit only a minimal non-secret baseline (`PATH`, `HOME`, `LANG`, `TERM`, `TMPDIR`, `USER`, `XDG_*`). If `gh` authenticates with an environment token rather than its `hosts.yml` login, allowlist it explicitly in `config.yaml`:

```yaml
gh_env: [GH_TOKEN]
```

## Operations

| Operation | Effect | Purpose |
| --- | --- | --- |
| `gh.pr_for` | read | The open pull request for a branch, if any. |
| `gh.pr_checks` | read | CI checks for a pull request's head commit (`{head, checks, complete, passed}`; zero checks reports `complete: false, passed: false`). |
| `gh.pr_checks_wait` | read | Poll CI checks for a pull request until complete, head moves, or timeout (`{state, head, checks, complete, passed}`). |
| `gh.pr_open` | idempotent write | Return the open pull request for a branch, or open a new one into the trunk and check its URL against a fresh lookup of open pull requests. |
| `gh.pr_create` | write | Open a pull request from a branch into the trunk. |
| `gh.pr_merge` | write | Merge an open pull request, matching its exact head commit. |
| `gh.issue_list` | read | List issues in a configured repository (`state`, `labels`, `since`, `limit ≤ 100`). |
| `gh.issue_read` | read | Read one issue and its comments from a configured repository (bodies capped). |
| `gh.issue_comment` | idempotent write | Post a comment on an issue once, keyed by content so retries do not double-post. |

## Grant scope keys

- `on: {repo: NAME}` (matching a configured repository name).
- `into`: empty.

```bash
summonr allow open-pr --from gh --select pr_open --on repo=summonr
```

## Held-write binding

- **Bound (`gh.pr_merge`):** records the open pull request's URL, head SHA, base branch, and base SHA when available, and re-checks them just before merging. GitHub CLI enforces the head SHA on the server; a base-branch change after the approval check can still race the merge (see [What is not built yet](../not-built-yet.md)). Fork pull requests are outside scope.
- **Unbound (`gh.pr_open`, `gh.pr_create`, `gh.issue_comment`):** no target-digest binding adapter; holding these writes requires `unbound: true` on the step.
