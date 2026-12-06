# Isolating your agent (Step Zero)

> **If your agent shares your OS user and shell, Summonr's wards bind the rituals it runs, not the agent itself.**

Summonr's local **core** (daemon) authenticates Unix socket connections (`core.sock`, mode `0600`) by OS user credentials. An agent with a shell running as your OS user can talk directly to `core.sock` (or read local key files) and act as you—including running `summonr allow`, `summonr petition permit`, or `summonr proposal accept`.

Summonr is not an OS sandbox. Before Chapter 1 of the tutorial, choose one of the two real setups below.

## Option A: MCP only, no shell (recommended for the tutorial)

Create a named **familiar** (`builder`) from **your** terminal and connect your agent over MCP with shell execution disabled:

```bash
export SUMMONR_HOME="$(mktemp -d)"
summonr familiar new builder
# Connect your MCP client (no shell tool enabled) to:
#   summonr --home "$SUMMONR_HOME" mcp --name builder
```

**What your agent can do in Option A (verified on `summonr 0.3.0`):**
- Even with **zero allowed rituals**, call `compile_ritual` (offline type/contract check) and `propose_ritual` (submits a `pr-…` proposal to your queue).
- Once **you** accept the proposal (`summonr proposal accept ID`) and allow it (`summonr familiar allow builder morning-brief`), call `preview_ritual`, `run_ritual`, `drill_ritual`, `record_ritual`, `replay_ritual`, `get_record`, and `list_held_actions`.

**What your agent cannot do in Option A:**
- It cannot reach `core.sock`, inscribe rituals directly, issue or confirm grants (`allow`), permit or deny petitions, accept proposals, record assay baselines, or see any ritual you did not allow.

## Option B: Separate OS user or container (for a shell-capable agent)

If your agent needs a shell (for example Claude Code or Codex editing files in a workspace), run it as a **separate OS user** (or inside an unprivileged container) that cannot read your `$SUMMONR_HOME` or `core.sock`:

```bash
# 1. Create a dedicated OS user for the agent (as root / sudo)
sudo useradd -m -s /bin/bash summonr-agent

# 2. Summonr creates and tightens its state, config (where core.key lives), and runtime dirs to 0700 on start
#    (and summonr.db / -wal / -shm to 0600). If you use a custom SUMMONR_HOME, ensure the parent dir is 0700 too:
chmod 700 "${SUMMONR_HOME:-$HOME/.local/state/summonr}"
chmod 700 "${XDG_CONFIG_HOME:-$HOME/.config}/summonr" 2>/dev/null || true
chmod 700 "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/summonr" 2>/dev/null || true

# 3. Verify the agent user cannot access your core, database, or core.key
sudo -u summonr-agent ls "${SUMMONR_HOME:-$HOME/.local/state/summonr}"
sudo -u summonr-agent ls "${XDG_CONFIG_HOME:-$HOME/.config}/summonr" 2>/dev/null || true
# Expected: Permission denied
```

**What your agent can do in Option B:**
- Draft YAML files in a shared project directory, run `summonr compile` offline, and test with its own throwaway `SUMMONR_HOME` (or connect to your core over Streamable HTTP MCP `summonr mcp http 127.0.0.1:8787` using a named familiar / OAuth 2.1 `mcp_auth`).

**What your agent cannot do in Option B:**
- It cannot touch your `$SUMMONR_HOME`, `core.sock`, or key files. **You** run `inscribe`, `allow`, `--confirm`, `petition permit`, `familiar allow`, `proposal accept`, and `assay --baseline` from your own OS user's terminal.

## Summonr warns you

On Linux, the CLI checks its process ancestry when you run an owner command (`allow`, `petition permit`, `proposal accept`, `familiar allow`, `dataset export` and the other owner-only commands). If it finds a known agent (`claude`, `codex`, `gemini`, `antigravity`, `cursor-agent`, `aider`, `opencode`, `goose`), it prints one warning and still runs the command: it is a reminder, not a wall. Set `SUMMONR_NO_AGENT_WARNING=1` to silence it.
