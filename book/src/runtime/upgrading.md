# Upgrading and recovering

> *Slain upon the sea and his body taken by the waves. That was not a good portent.*
>
> — Michael Moorcock, *Elric of Melniboné*

## Upgrade the core and its clients

1. Check `summonr --version`, `type -a summonr`, and `summonr core status`. Compare the core's running binary path with the paths used by your shell, your service manager, and each MCP client's configuration. For example, alice might have copies in `/home/alice/.cargo/bin/summonr` and `/usr/local/bin/summonr`.
2. Close the MCP clients that use Summonr and stop any leftover `summonr mcp` processes. A process keeps running its loaded binary after the file is replaced and may try to start a core when it next needs one.
3. Install the same binary everywhere, then run `summonr core restart`. Reopen the MCP clients and confirm the running version and path with `summonr core status`. If `systemd` supervises the core, `core status` reports the unit and `core stop`/`core restart` refuse with the `systemctl` command to run instead (for example `sudo systemctl restart summonr-core`).

When Linux user lingering is enabled (`Linger=yes`), logging out leaves the user service manager running with its old groups. Reboot to refresh group membership for lingering services, or use `newgrp GROUP` to start a shell with the new group and launch the affected command from that shell.

## Re-check saved rituals

Run `summonr inscribe --check-all` or `summonr inscribe check all`. The command checks each saved version against the current validator and reports the validation error and recorded source path, when available. It leaves saved definitions intact. Fix the source file and use `summonr inscribe FILE --replace` to save a corrected version. Review affected grants before confirming them for the new version.

## Recovery

If startup reports a version mismatch, align the binaries and restart as described above. Databases first written by releases that predate version tracking may report an unknown writer.

If the core reports an audit or epitaph integrity failure, run `summonr audit verify --json` for the recorded failure details. Preserve the state directory and its SQLite files before making repairs. If a migration prevents the core from starting, inspect `core.log` and keep the database and the migration error for recovery from a verified backup.
