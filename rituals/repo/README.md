# Repository rituals

Zero-model rituals for small repository chores. They refuse anything off-script and never touch uncommitted work. See the book's *Repositories* guide for details.

| Ritual | Does |
| --- | --- |
| `repo-status` | Each configured repository's branch, uncommitted changes, standing against its remote, and worktrees (read-only) |
| `start-branch REPO BRANCH` | Creates the branch at an up-to-date trunk, in its own worktree beside the main checkout |
| `commit-work REPO BRANCH MESSAGE` | Commits everything in that worktree with your message; refuses secrets, large files and the trunk |
| `land-branch REPO BRANCH` | Checks everything is clean and a fast-forward, runs the tests, fast-forwards the trunk, pushes, verifies the remote |
| `clean-merged REPO` | Removes worktrees and branches fully merged and clean; keeps the rest and says why |
| `open-pr REPO BRANCH` | Pushes a clean branch and opens a pull request into the trunk, or reports the open one |
| `land REPO BRANCH` | Pushes a clean branch, opens or finds its PR, waits for CI, merges on green bound to the exact passing head SHA, and cleans up the remote branch, worktree, and local branch |
| `update-summonr TAG INSTALL_DIR` | Verifies a `vX.Y.Z` release tag on `origin`, builds and tests it in a clean temporary checkout, backs up the existing binary to `.prev`, installs atomically, and checks `--version` |
| `bug-scan`, `bug-scan-tuned` | Scan a change given as `diff_patch` (a unified diff) for Rust and Python bug hazards; verdict `flag`, `clear` or `unknown`. Pure data: no grant (also `summonr checker NAME FILE`) |
| `bug-scan-tree ROOT` | The directory sweep over a checkout (needs a file grant); any unreadable directory or file makes the verdict `unknown`, and so does a hit from a file's first `#[cfg(test)]` line on |

Each ritual publishes its result schema in `describe_ritual`. `repo-status`
returns one item per repository. Read `outputs.report` for a completed item
or `error` for an item that failed.

## Set up

1. List each repository in `config.yaml` (the only repositories these rituals can reach):

   ```yaml
   repos:
     summonr:
       path: /home/you/Work/summonr
       trunk: master
       remote: origin
       test: cargo test --offline
   ```

2. Inscribe the rituals and grant them their reagents:

   ```bash
   for r in repo-status start-branch commit-work land-branch clean-merged open-pr land; do summonr inscribe rituals/repo/$r.yaml; done
   summonr allow repo-status --from git --all
   summonr allow land-branch --from git --all
   summonr allow land-branch --from trial --all
   summonr allow clean-merged --from git --all
   summonr allow start-branch --from git --all
   summonr allow commit-work --from git --all
   summonr allow open-pr --from git --all
   summonr allow open-pr --from gh --all
   summonr allow land --from git --all
   summonr allow land --from gh --all
   ```

3. To let an agent run them (one call instead of many):

   ```bash
   summonr familiar new claude
   summonr familiar allow claude repo-status start-branch commit-work land-branch clean-merged open-pr land
   claude mcp add --scope user summonr -- summonr mcp --name claude
   ```

## Updating Summonr (`update-summonr`)

`update-summonr` uses scoped `cmd` commands backed by `scripts/update-summonr-helper` so the owner pins both the repository path and the allowed `install_dir` in `config.yaml` (never hard-coded in the ritual).

1. Declare the six commands in `config.yaml` (replace `/home/you/...` with your absolute paths):

   ```yaml
   commands:
     update-summonr-version:
       effect: read
       program: /home/you/Work/summonr/scripts/update-summonr-helper
       cwd: /home/you/Work/summonr
       args: [version, --install-dir, "${install_dir}"]
       params:
         install_dir: {enum: [/home/you/.local/bin]}
     update-summonr-fetch-tag:
       effect: read
       program: /home/you/Work/summonr/scripts/update-summonr-helper
       cwd: /home/you/Work/summonr
       args: [fetch-tag, --tag, "${tag}"]
       params:
         tag: {max_length: 32}
     update-summonr-build:
       effect: read
       program: /home/you/Work/summonr/scripts/update-summonr-helper
       cwd: /home/you/Work/summonr
       timeout_ms: 1200000
       args: [build, --tag, "${tag}", --commit, "${commit}"]
       params:
         tag: {max_length: 32}
         commit: {max_length: 40}
     update-summonr-test:
       effect: read
       program: /home/you/Work/summonr/scripts/update-summonr-helper
       cwd: /home/you/Work/summonr
       timeout_ms: 1200000
       args: [test, --work-dir, "${work_dir}"]
       params:
         work_dir: {max_length: 4096}
     update-summonr-install:
       effect: write
       program: /home/you/Work/summonr/scripts/update-summonr-helper
       cwd: /home/you/Work/summonr
       args: [install, --tag, "${tag}", --work-dir, "${work_dir}", --install-dir, "${install_dir}"]
       params:
         tag: {max_length: 32}
         work_dir: {max_length: 4096}
         install_dir: {enum: [/home/you/.local/bin]}
     update-summonr-cleanup:
       effect: read
       program: /home/you/Work/summonr/scripts/update-summonr-helper
       cwd: /home/you/Work/summonr
       args: [cleanup, --work-dir, "${work_dir}"]
       params:
         work_dir: {max_length: 4096}
   ```

2. Inscribe the ritual and grant its commands once:

   ```bash
   summonr inscribe rituals/repo/update-summonr.yaml
   summonr allow update-summonr --from cmd --select read --on command=update-summonr-version
   summonr allow update-summonr --from cmd --select read --on command=update-summonr-fetch-tag
   summonr allow update-summonr --from cmd --select read --on command=update-summonr-build
   summonr allow update-summonr --from cmd --select read --on command=update-summonr-test
   summonr allow update-summonr --from cmd --select read --on command=update-summonr-cleanup
   summonr allow update-summonr --from cmd --select write --on command=update-summonr-install
   ```

3. Run it with a release tag and your install directory:

   ```bash
   summonr run update-summonr --arg tag=v0.4.1 --arg install_dir=/home/you/.local/bin --wait
   ```

4. After `state: installed`, run the two follow-up commands yourself (the ritual never restarts the core and never uses `sudo`):

   ```bash
   summonr core restart
   sudo install -m 0755 ~/.local/bin/summonr /usr/local/bin/summonr
   ```
