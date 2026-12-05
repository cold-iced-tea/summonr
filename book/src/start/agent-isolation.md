# Isolating your agent

Summonr's local **core** (daemon) authenticates Unix socket connections (`core.sock`, mode `0600`) by OS user credentials. **If an AI agent has a shell running as your OS user, it can talk directly to `core.sock` (or read local key files) and act as you**, including running `summonr allow`, `summonr petition permit`, or `summonr proposal accept`.

Summonr is not an OS sandbox. Familiar bounds hold when you use one of the two setups below.

## Option 1: MCP only (no shell)

Connect the agent exclusively over MCP as a named **familiar** (`summonr mcp --name herald`) in a client where shell execution is disabled. The MCP server signs every RPC with `herald`'s Ed25519 key and exposes only the rituals you allowed—MCP has no tools to issue grants, confirm hashes, permit petitions, or accept proposals. See [MCP reference](../cli-mcp/mcp.md).

## Option 2: Separate OS user (or container) for a shell-capable agent

If your agent needs a shell (for example Claude Code or Codex editing code in a workspace), run the agent as a **separate OS user** (or inside a container) that cannot access your `$SUMMONR_HOME` or `core.sock`:

```bash
# 1. Create a dedicated OS user for the agent (as root / sudo)
sudo useradd -m -s /bin/bash summonr-agent

# 2. Ensure your Summonr home and socket directory are owner-only (0700)
chmod 700 "${SUMMONR_HOME:-$HOME/.local/state/summonr}"
chmod 700 "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/summonr" 2>/dev/null || true

# 3. Verify the agent user cannot see your core socket or key files
sudo -u summonr-agent ls "${SUMMONR_HOME:-$HOME/.local/state/summonr}"
# Expected: Permission denied
```

Then either:
- **Expose Summonr to the agent over Streamable HTTP MCP** (`summonr mcp http 127.0.0.1:8787`, using a dedicated familiar or OAuth 2.1 `mcp_auth`—see [Configuration and providers](../runtime/config.md)), or
- **Run the agent's coding session in its own unprivileged container** (Docker / Podman / bubblewrap) with only the project workspace mounted—never `$HOME/.config/summonr`, `$HOME/.local/state/summonr`, or `$XDG_RUNTIME_DIR/summonr`.

In both setups, you run owner-only commands (`allow`, `--confirm`, `petition permit`, `familiar allow`, `proposal accept`) from **your** OS user's terminal, while the agent builds and runs from its isolated account.
