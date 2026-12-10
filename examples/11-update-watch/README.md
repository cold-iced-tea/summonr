# Update Watch

Update Watch checks an Omarchy desktop for official Arch and AUR updates, matches recent Arch news to installed packages, and compares the installed and running llama.cpp builds with the latest upstream release. It reports the last full upgrade, whether the running kernel's modules are still installed, and whether GPU work is active. A systemd user timer runs the saved Summonr ritual on Sundays at 10:00 local time and catches up after a missed run.

The ritual writes a dated brief. When packages are pending, it files a held update action and sends a desktop notification. Package installation starts only after the desktop owner reviews the brief, permits the action and proceeds in the terminal. Hand-installed tools such as llama.cpp are reported for separate review.

## Install

Use the owner's Omarchy desktop terminal with `summonr`, Python 3, `checkupdates` (from `pacman-contrib`), `yay`, `notify-send`, `hyprctl`, `xdg-terminal-exec` and a working systemd user session. For the optional news summary, configure a Summonr provider and model such as `openai/local-worker`.

```bash
UW_LLAMA_ROOT="$HOME/.local/share/llama.cpp" UW_MODEL=openai/local-worker ./install.sh
```

Set `UW_LLAMA_ROOT` to the directory containing your `llama-b*` builds. Use `UW_SUMMONR_BIN` to select a specific Summonr executable if needed. The installer shows its file changes, configuration diff, exact grants, and timer actions, then asks once. The script installs the example as your user. If it cannot merge the commands safely, it prints marked blocks for you to merge into the existing configuration before retrying.

Check the timer or request a brief on demand with these commands.

```bash
systemctl --user list-timers summonr-update-watch.timer
summonr run update-watch --wait --json
```

When an update is pending the run ends `held` with exit code 6: the brief is written and the update terminal waits for your approval. The service unit counts that as success.

## Read the brief and approve an update

Open `~/.local/state/update-watch/brief-YYYY-MM-DD.md`, or `update-watch/brief-YYYY-MM-DD.md` under `$XDG_STATE_HOME`. Start with the manual steps and kernel or GPU notes. The counts show which updates affect the kernel, graphics stack or desktop. The llama.cpp line compares the newest installed build, the builds in use, and the latest release. When the GPU is busy or the optional summary is unavailable, follow the linked Arch posts directly.

Review the latest brief, follow any linked pre-update instructions, and wait for active GPU work to finish. Then run the command printed in the brief, substituting its petition ID.

```bash
summonr petition permit <id>
```

Summonr checks that the pending package list still matches the one you reviewed. Exit status `5` means it changed. Run the check again and review the new brief. A permit with a matching list opens the desktop terminal running `omarchy update`, where you can review the prompts and enter your password. Omarchy's update flow can take a snapshot, run migrations, update mise tools, remove orphaned packages and restart services. The next brief reports the recorded upgrade and reboot status.

## Uninstall

Run `./uninstall.sh` with the same Summonr and XDG paths. It shows and confirms the changes, disables the timer, removes the pack's files and command block, and withdraws the grants added by the installer. Existing briefs and shared core history stay available. Summonr retains the saved ritual in the shared core because the CLI has no individual removal command.

## Test offline

From the repository root, build the local binary and run the helper and scenario tests. The scenarios run in disposable Summonr homes with fixture commands and a loopback HTTP stub.

```bash
cargo build
python3 -B -m unittest examples/11-update-watch/test_helpers.py examples/11-update-watch/test_scenarios.py
```

For an install/uninstall rehearsal, run both scripts with `UW_DRY_SYSTEMD=1` and temporary `HOME`, `SUMMONR_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` and `XDG_RUNTIME_DIR` values. The scripts print the systemd commands and apply the other changes only to the chosen temporary locations.
