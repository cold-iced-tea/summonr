# Isolating your agent (Step Zero)

> *One Ring to rule them all, One Ring to find them, One Ring to bring them all and in the darkness bind them.*
>
> — J.R.R. Tolkien, *The Lord of the Rings*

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

## Option B: Separate OS user with `agent.sock` (Linux, for a shell-capable agent)

If your agent needs a shell (for example Claude Code or Codex editing files in a workspace), run it as a **separate OS user** and connect it to Summonr's second socket, **`agent.sock`** (Linux-only; authenticates every connection by kernel `SO_PEERCRED` peer UID).

`core.sock` stays mode `0600` in your `0700` runtime directory so the agent user can never reach owner authority. `agent.sock` lives in a separate `0750` group-owned directory (mode `0660`, group `summonr-agents`)—separate because on systemd Linux `$XDG_RUNTIME_DIR` (`/run/user/<uid>`) is mode `0700` and cannot be traversed by another user.

1. **Create the group, agent user, and socket directory (owner, with `sudo`):**

   ```bash
   sudo groupadd summonr-agents
   sudo useradd -m -s /bin/bash -G summonr-agents summonr-agent
   sudo usermod -aG summonr-agents "$USER"   # log out/in (or `newgrp summonr-agents`) so your core can chgrp the socket
   sudo install -d -m 0750 -o "$USER" -g summonr-agents /run/summonr-agents
   ```

   `/run` is cleared on reboot. To recreate the directory at boot, add a tmpfiles rule:

   ```bash
   echo "d /run/summonr-agents 0750 $USER summonr-agents -" | sudo tee /etc/tmpfiles.d/summonr-agents.conf
   ```

   The agent user also needs to run `summonr`. If your binary lives under your home directory (for example `~/.cargo/bin`), install a copy where every user can run it: `sudo install -m 0755 "$(command -v summonr)" /usr/local/bin/summonr`.

2. **Create the familiar and map the OS user in `~/.config/summonr/config.yaml` (owner):**

   ```bash
   summonr familiar new builder
   summonr familiar allow builder morning-brief
   ```

   ```yaml
   agents:
     group: summonr-agents
     dir: /run/summonr-agents
     users:
       summonr-agent: {familiar: builder}
   ```

   Restart the core (`summonr core restart`). Unknown OS users, missing familiars, or listing your own owner UID are rejected at startup.

3. **Add the non-interactive `sudo` rule and launch the agent with `summonr possess` (or `summonr launch`):**

   Possession always requires a separate OS user (there is no same-user mode). Add a `NOPASSWD` rule in `/etc/sudoers.d/summonr-possess` (via `sudo visudo -f /etc/sudoers.d/summonr-possess`) so `sudo -n` can run `env -i` as `summonr-agent`:

   ```text
   <your-username> ALL=(summonr-agent) NOPASSWD: /usr/bin/env  # lets <your-username> run any command as less-privileged user summonr-agent
   ```

   Configure `summonr-agent`'s MCP client once (it honours `SUMMONR_SOCKET` automatically):

   ```bash
   sudo -u summonr-agent claude mcp add --scope user summonr -- summonr mcp
   ```

   Then launch Claude Code under `builder`'s identity and limits in one command:

   ```bash
   summonr possess builder -- claude
   # plain spelling: summonr launch builder -- claude
   ```

   `summonr possess` clears the environment (`env -i`), sets `SUMMONR_SOCKET=/run/summonr-agents/agent.sock`, records the possession in `audit_log` (`summonr launch list` / `summonr launch end ID`), and returns the child's exit code. See [Possession](../schools/conjuration/possession.md).

### Check your setup

Run `summonr launch check` (or `summonr possess check`) at any point during or after setup. It is strictly read-only—it checks your `agents:` config, group membership in this session, socket directory and `tmpfiles.d` rule, running core and `agent.sock`, each OS user, familiar, `sudo -n`, `summonr` version on the possession `PATH`, and that the agent user **cannot** read your state, config, `core.key`, or connect to `core.sock`—and prints the exact fix for each failure in order:

```text
$ summonr launch check
CHECK            USER               STATUS DETAIL
config           -                  ok     agents: configured (group `summonr-agents`, 1 user(s))
group            -                  ok     group `summonr-agents` exists (gid 980)
owner_in_group   -                  ok     `alice` is in `summonr-agents` in this session
socket_dir       -                  ok     /run/summonr-agents (alice:summonr-agents, 0750)
tmpfiles         -                  warn   /run/summonr-agents is under /run and not in /etc/tmpfiles.d/*.conf (will be cleared on reboot)
core             -                  ok     core running; /run/summonr-agents/agent.sock (group summonr-agents, 0660)
user             summonr-agent      ok     user `summonr-agent` exists (uid 1001)
user_in_group    summonr-agent      ok     `summonr-agent` is in `summonr-agents`
familiar         summonr-agent      ok     familiar `builder` exists and is active
sudo             summonr-agent      ok     sudo -n -u summonr-agent -- /usr/bin/env true succeeded
binary           summonr-agent      ok     summonr 0.3.2 on possession PATH
boundary         summonr-agent      ok     cannot read state dir, config dir, core.key, or connect to core.sock

All checks passed (1 warning).

Warnings:
1. echo "d /run/summonr-agents 0750 alice summonr-agents -" | sudo tee /etc/tmpfiles.d/summonr-agents.conf
```

Pass a familiar name (`summonr launch check builder`) to check one user, or `--json` for machine-readable output. The command exits `0` when all checks pass (warnings allowed) and `15` when any check fails.

4. **Verify the boundary:**

   ```bash
   # Agent user cannot read your state, config, or core.key (Summonr sets 0700 / 0600 on start):
   sudo -u summonr-agent ls "${XDG_STATE_HOME:-$HOME/.local/state}/summonr"
   sudo -u summonr-agent ls "${XDG_CONFIG_HOME:-$HOME/.config}/summonr"
   # Expected: Permission denied

   # An owner command over agent.sock is refused with exit 4 and audited as `agent_socket.refused`
   # under actor `agent:summonr-agent/builder`:
   sudo -u summonr-agent summonr --home /tmp/agent-check allow morning-brief --from file --select read_text --on root=/tmp
   # Expected: cannot reach owner's core.sock; over agent.sock, owner RPCs (grant, petition_decide,
   # proposal_accept, familiar_new, inscribe, exhume, assay) return exit 4 (`not_authorized`).
   ```

**What your agent can do in Option B:**
- Use its shell inside its own workspace, and call `compile_ritual`, `propose_ritual`, allowed rituals (`morning-brief`), and familiar read tools over `agent.sock` with `builder`'s exact authority.

**What your agent cannot do in Option B:**
- It cannot read `$SUMMONR_HOME`, `core.sock`, `core.key`, or `summonr.db`. Any owner RPC or spoofed `caller` sent to `agent.sock` is refused in the core with exit `4` and logged to `audit_log` as `agent_socket.refused` under `agent:summonr-agent/builder`. **You** run `inscribe`, `allow`, `--confirm`, `petition permit`, `familiar allow`, `proposal accept`, and `assay --baseline` from your own OS user's terminal.

## Summonr warns you

On Linux, the CLI checks its process ancestry when you run an owner command (`allow`, `petition permit`, `proposal accept`, `familiar allow`, `dataset export` and the other owner-only commands). If it finds a known agent (`claude`, `codex`, `gemini`, `antigravity`, `cursor-agent`, `aider`, `opencode`, `goose`), it prints one warning and still runs the command: it is a reminder, not a wall. Set `SUMMONR_NO_AGENT_WARNING=1` to silence it.
