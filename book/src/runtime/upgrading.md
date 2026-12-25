# Upgrading and recovering

> *Slain upon the sea and his body taken by the waves. That was not a good portent.*
>
> — Michael Moorcock, *Elric of Melniboné*

## Before installing on hosts with remote listeners or HTTP MCP

`summonr listen` and `summonr mcp http` now refuse unencrypted binds on non-loopback addresses (exiting with status `2`), and `summonr mcp http` no longer prints the secret-bearing `/mcp/<token>` URL to stdout. Complete these checks on each machine before installing an upgrade over a live deployment:

1. **Inventory every listener.** List the actual bind addresses, service users, and configuration directories for all `summonr listen` and `summonr mcp http` processes, including peer and witness links. Wildcard binds (`0.0.0.0`, `[::]`), private or non-loopback interfaces, hostnames with mixed DNS answers, and IPv4-mapped IPv6 loopback (`[::ffff:127.0.0.1]`) all require TLS. Plain HTTP still works on `127.0.0.0/8`, `::1`, and hostnames resolving exclusively to loopback when `tls` is unset. Note that a shared `config.yaml` enables TLS for both `listen` and `mcp http`, including any local consumers of those listeners.
2. **Stage TLS certificates and keys.** On each remote listener, place regular PEM files for a certificate chain matching the hostname clients connect to and an owner-only private key (`chmod 0600`) readable by the service account, then set `tls: {cert: /path/to/chain.pem, key: /path/to/key.pem}` in the effective `config.yaml` (see [Configuration and providers](config.md)). Alternatively, switch local-only services to an actual loopback bind address.
3. **Coordinate HTTPS across every caller.** Update reverse proxies, MCP clients, and pinned peers in both directions from `http://` to `https://`. Preserve and verify each peer's original Ed25519 public key—changing a named peer's URL via the CLI requires removing and re-adding the peer. Summonr's peer HTTP client uses `ureq`'s bundled WebPKI root certificates, so installing a private CA in the OS trust store has no effect on it. For a self-signed certificate or a private CA, set [`peer_tls`](config.md#a-home-made-certificate-for-a-peer-peer_tls) on each caller, after that caller is upgraded: older releases refuse a config with a key they do not know. Test each caller before cutting over.
4. **Stop scraping `summonr mcp http` startup output.** In token mode, have the client read and trim `mcp_token` directly from the effective config directory and assemble `https://host:port/mcp/<token>` in memory; avoid printing it, passing it in command-line arguments, or logging URL paths in access logs. OAuth clients use `/mcp`. Effective config directories are `$SUMMONR_HOME/config` for flat homes, `$SUMMONR_HOME/current/config` for generation homes, and the resolved XDG config directory for default homes.
5. **Stop, back up, migrate offline, and verify.** Stop the old cores, dependent listeners, and MCP clients, then back up each home including its keys. For custom flat homes, v0.5.0 used `state/core.lock` while current builds use `core.lock` at the home root—do not rely on cross-version lock exclusion. After installing, run `summonr core migrate` offline, restart the services, and verify both directions of each peer and witness link.

## Upgrade the core and its clients

An upgrade never leaves a reader older than the database it reads. The order is: **stop** every core, **install** one binary, **back up** the state database, **migrate**, **start**, **verify**.

1. **Look.** `summonr doctor` lists every summonr on `PATH`, in systemd units and in MCP client configs, with each copy's hash and build, and flags copies that differ. `summonr --version` shows this binary's version, commit and schema.
2. **Build** the release you are installing, as your user: check out its tag (`v<version>`, on `origin/master`) and run `cargo build --release --locked -j 4`.
3. **Stop** every core that will run the new binary, and close the MCP clients that start `summonr mcp` (a process keeps running its old binary after the file is replaced). For a core you started: `summonr core stop`. For a core under systemd: `sudo systemctl stop UNIT` (and any unit that depends on it, such as a `listen` service).
4. **Install**: `./target/release/summonr self-install`. It refuses a dirty, untagged or off-master build (unless `--dev`) and refuses when any state database it can see is at a newer schema than the binary. If the canonical directory is root's, run the root commands it prints, then run `self-install` again to link the other copies. See [Install one binary](../start/install.md#install-one-binary).
5. **Back up and migrate**, with the core still stopped: `summonr core migrate` (for a service's database, run it as the service's user with its `SUMMONR_HOME`). It refuses while a core holds the database, refuses a database newer than the binary (naming both builds), copies the database to `state/backups/summonr-schema<N>-<writer>-<time>.db` (owner-only) and checks the copy before it migrates anything. The copy is written under a `.partial` name and renamed only after it verifies and is on disk, so an interrupted backup never looks like a real one; use the exact path it prints. If nothing needs migrating it says so and copies nothing, so take a full copy of the state home (database, keys, config) yourself before an upgrade, with the core stopped. A core that starts on an older database does the same backup itself before migrating, so skipping this step never skips the backup.
6. **Start** the cores again (`summonr core restart`, or `sudo systemctl start UNIT`), then reopen the MCP clients.
7. **Verify**: `summonr doctor` exits `0` when every copy is the one binary and no process still runs a replaced one; `summonr core status` shows the running core's version and path.

Backups are full copies; delete old ones from `state/backups/` when you no longer need them.

### Downgrades

A binary refuses a database written at a newer schema, and the error names both builds: the database's last writer (version and commit) and the binary that refused. Install a build at least as new as the writer. To go back to an older release after a migration, restore the backup taken before it (with every core stopped) together with the previous binary (`self-install` keeps it as `summonr.prev-<sha12>` next to the canonical one, and never overwrites it). Restore each by copying to a temporary name in the same directory and renaming it over the live file, never by copying onto a binary that may be running.

### Versions and schemas

`summonr --version` prints `summonr 0.6.0 (1a2b3c4d5e6f, schema 21)` for a release build. A build from a dirty, untagged or off-master checkout says `0.6.0-dev`, and `dirty` when the tree had changes. The core records its build in the database it writes, so a mismatch error can tell two builds of the same version apart. Every change to the database schema comes with a crate version bump; a test fails otherwise.

When Linux user lingering is enabled (`Linger=yes`), logging out leaves the user service manager running with its old groups. Reboot to refresh group membership for lingering services, or use `newgrp GROUP` to start a shell with the new group and launch the affected command from that shell.

## Re-check saved rituals

Run `summonr inscribe --check-all` or `summonr inscribe check all`. The command checks each saved version against the current validator and reports the validation error and recorded source path, when available. It leaves saved definitions intact. Fix the source file and use `summonr inscribe FILE --replace` to save a corrected version. Review affected grants before confirming them for the new version.

## Recovery

If startup reports a version mismatch, run `summonr doctor`, install one binary everywhere and restart as described above. Databases first written by releases that predate version tracking may report an unknown writer.

If the core reports an audit or epitaph integrity failure, run `summonr audit verify --json` for the recorded failure details. Preserve the state directory and its SQLite files before making repairs. If a migration prevents the core from starting, inspect `core.log` and keep the database and the migration error. The copy in `state/backups/` was taken and checked before the migration began; restore it with every core stopped.
