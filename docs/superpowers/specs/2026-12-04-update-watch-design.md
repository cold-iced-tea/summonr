# Update watch: weekly brief-and-hold updates for the owner's Omarchy machine

Status: design, awaiting owner approval. Builder check done; its points settled as noted. Date: 2026-12-04.

## Why

The owner's machine is an Omarchy (rolling Arch) desktop that also runs the Summonr lab: a llama.cpp server on an RX 7900 XTX, Codex/agy/Claude agents, Hermes. On 2026-12-04 the owner hit stale software all day: the last full upgrade was 2026-11-11, 537 repo packages were pending (kernel 7.2 to 7.3, AMD GPU firmware, Hyprland 0.56 to 0.57), AUR packages were months behind (hermes-desktop built September, discord 130 days), and the hand-installed llama.cpp build `b12336` could not load a new model architecture (`inkling2_loop`), which stopped a model bake-off. Nothing told the owner any of this was drifting.

Success: the owner never again finds out about drift by hitting it. Once a week they get a short brief, and updating costs them one approval and their sudo password.

## Goals

- Weekly, on a timer: find what is out of date in three sources: official repos, the AUR, and hand-installed tools outside any package manager (starting with llama.cpp).
- Tell the owner what is risky, not just what is pending: kernel, GPU firmware/Mesa/Vulkan, Hyprland, and any Arch news post that asks for manual intervention on a package that is installed.
- File the update as a Summonr held action. Approving it opens a terminal running `omarchy update`; the owner watches it and types their sudo password there.
- On the following run, report what the last update changed and whether a reboot is still pending.

## Non-goals

- Installing anything unattended: nothing installs until the owner approves, watches a terminal, and types their sudo password. (`omarchy update` itself passes `--noconfirm` to pacman and yay after its own "continue?" prompt; that is acceptable because the owner launched it and is watching. No passwordless sudo is added.)
- Updating hand-installed tools. They are reported with their gap (e.g. "llama.cpp b12336, latest b12xxx, N releases behind"); upgrading one is a separate, later decision.
- Rollback or snapshots, and multi-machine fleets.
- A Summonr scheduler. Summonr has none (`rite` is reserved and not built); a systemd user timer triggers the run, as the owner's mail-sync and radicale timers already do.

## Anti-goals (a failure even if it works)

- A brief the owner learns to ignore: long lists, every package, weekly alarm about nothing. Lead with what needs a decision; collapse the rest to counts.
- Approval that acts on something other than what was reviewed.
- Interrupting GPU work: the brief must say when a llama-server or benchmark is running, so the owner does not reboot under one.
- A model deciding what is risky when a rule can. Package-name rules are code.

## Constraints

- Built on Summonr as it is: a saved ritual with `cmd.read`/`cmd.write` over owner-defined `commands:` in `config.yaml`, `http.get_text`/`get_json` with origin grants, `file.write_text` under a granted root, `hold: true` petitions with a `digest_command`, and `summonr petition permit`.
- Authority stays outside the model (AGENTS.md): grants are the owner's to give, held actions are the owner's to approve.
- The ritual runs on the owner's real Summonr core. Builders develop and test only in temp homes; installing the commands, grants, ritual and timer on the real core is done by the owner (or with their explicit say-so).
- Arch does not support partial upgrades, so the approved update always syncs and installs everything current at the moment it runs. Approval is bound to the list reviewed **at the moment of approval** (the digest check), not to the exact packages installed minutes later; the terminal shows any difference. Pinning a package list was rejected because a pinned partial upgrade is the unsafe thing on Arch.
- A permitted write must finish within ten minutes, so the approved command must only launch the terminal and return.
- Model: the owner's local Gemma via the configured provider. If the model is unreachable (GPU paused, server down) the brief still goes out, without the news summary, and says so.

## Approaches considered

1. **Approve to open a terminal (chosen).** The held `cmd.write` runs `hyprctl dispatch exec` to launch the owner's terminal running `omarchy update`. Hyprland owns the window, so the command returns at once. Password stays in the terminal; the owner sees every prompt, which Arch sometimes needs.
2. **Approve to run silently.** The core runs `pacman -Syu --noconfirm` itself. Rejected: needs passwordless sudo for pacman (anything that can trigger the ritual can update the system) and runs unattended through manual-intervention cases.
3. **Brief with a command to paste.** No held action. Rejected: approval becomes the owner remembering, which is how the machine drifted.

## Design

One ritual, `update-watch`, run weekly by `summonr-update-watch.timer` (systemd user unit, `Persistent=true` so a missed week runs at next boot/login).

**Gather (code, `cmd.read`):**
- `pending-repo`: `checkupdates` (no root, separate sync DB), one line per package.
- `pending-aur`: `yay -Qua`.
- `last-upgrade`: time of the last "starting full system upgrade" in `/var/log/pacman.log`, and the packages it changed.
- `reboot-pending`: running kernel (`uname -r`) vs installed `linux` package version.
- `gpu-busy`: whether a llama-server, loom-serve or benchmark runner is running.
- `tool-versions`: installed llama.cpp build (from its install directory name).

**Gather (code, `http`):** Arch news RSS (`https://archlinux.org/feeds/news/`); llama.cpp latest release (`https://api.github.com/repos/ggml-org/llama.cpp/releases/latest`).

**Classify (code, pure `data`):** risk tiers by package-name rules: kernel (`linux`, `linux-*` headers/firmware), GPU stack (`mesa`, `vulkan-*`, `*amdgpu*`, `linux-firmware*`, `rocm*`), desktop (`hyprland*`, `omarchy*`, `quickshell`), everything else routine. News posts newer than the last full upgrade are matched to installed packages by name.

**Judge (model, one bounded step, skipped when `gpu-busy`):** Gemma is served by the same llama-server the lab benchmarks use, so a request during a benchmark would disturb its timings. When `gpu-busy` is true or the model is unreachable, the step is skipped and the brief says "news not summarized" and lists the matched posts' titles and links instead. given only the matched news posts' text and the pending list, say per post whether it requires a manual step before or after this update, quoting the post's instruction. Output schema-checked; the model cannot change tiers or file anything.

**Report (writes):**
- `file.write_text` the brief to `~/.local/state/update-watch/brief-YYYY-MM-DD.md` (granted root).
- `cmd.write notify` (not held): `notify-send` with the headline, e.g. "Updates: 537 repo (kernel, GPU firmware, Hyprland), 9 AUR. 1 Arch news step. Approve: summonr petition".
- `cmd.write run-update`, **`hold: true`**, `digest_command: pending-digest` (a `cmd.read` that hashes the sorted `checkupdates` + `yay -Qua` output). Permitting it launches the terminal. If anything new became pending since filing, the digest differs and the petition goes `stale` (exit 5); the owner approves the next one instead. No petition TTL: Summonr's `petition_ttl` is global (`config.yaml`), and setting it would also expire the owner's other petitions. Superseded petitions are harmless because their digest no longer matches (permitting one goes `stale`); the brief names only the newest id. Report the missing per-operation TTL as a gap in `book/src/not-built-yet.md`.
- If nothing is pending, no petition and no notification; the brief file still records the check.

**Brief shape** (top to bottom, short):

```
Update watch — 2026-12-11
Needs you: 1 Arch news step (mesa: remove X before updating). Reboot after (kernel 7.2 → 7.3).
GPU busy: llama-server running (lab benchmark). Update after it finishes.
Pending: 537 repo — kernel 1, GPU stack 14, desktop 6, routine 516. AUR 9 (hermes-desktop 2026.9 → 2026.11).
Last update: 2026-11-11, 412 packages. Reboot pending: no.
Outside pacman: llama.cpp b12336 → b12xxx (N behind).
Approve: summonr petition permit <id>   (opens a terminal running omarchy update)
```

**Install (owner):** add the commands to `config.yaml`, `summonr inscribe`, `summonr allow update-watch ...` for the commands, the two HTTP origins and the state directory, then enable the timer. The deliverable ships these as one reviewed script the owner runs, plus an uninstall.

## Left to the builder

- The launcher is a small script (`update-watch-open-terminal`) run by `cmd.write`; it finds the current Hyprland instance itself (newest socket under `$XDG_RUNTIME_DIR/hypr/`) rather than relying on the core's environment, which may come from systemd or predate a Hyprland restart. If no Hyprland session exists, it fails, and the petition ends `failed` with that reason.
- The brief also says that `omarchy update` takes a snapshot, runs Omarchy migrations, updates mise tools, removes orphans and restarts services, so nothing it does is a surprise.
- Commands never run through a shell, and pure `data` has no regex, XML or dates: parsing pacman.log, the RSS feed, date comparison and the sorted-hash digest are small `cmd.read` helper scripts shipped with the ritual.
- Exact command definitions and the terminal launcher spelling (`xdg-terminal-exec` vs Omarchy's launcher) — whichever opens the owner's default terminal from `hyprctl dispatch exec`, with the env the core needs (`HYPRLAND_INSTANCE_SIGNATURE`, `WAYLAND_DISPLAY`) passed via the command's `env:` list.
- How the ritual degrades when the model step fails (catch and continue, or a child ritual).
- Tests: a drill file with recorded command outputs covering nothing pending, routine only, kernel + news step, stale digest, model down. All in a temp home; no real core, no real update.
- Report any Summonr gap met along the way against `book/src/not-built-yet.md` rather than working around it.
