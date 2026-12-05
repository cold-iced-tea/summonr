# Update Watch Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A weekly `update-watch` ritual on the owner's Omarchy machine that writes a short brief of pending updates and risks, notifies, and files one held `cmd.write` that, when permitted, opens a terminal running `omarchy update`.

**Architecture:** Everything ships as `examples/11-update-watch/`: helper scripts (all parsing, no shell in Summonr), a `config.yaml` fragment (commands), the ritual, systemd user units, install/uninstall scripts for the owner, and an offline scenario test that runs the ritual in temp homes against recorded command output. Summonr itself changes only for gaps met on the way (reported, not worked around).

**Tech Stack:** Summonr rituals (YAML), POSIX sh / Python 3 stdlib helper scripts, systemd user units.

**Spec:** `docs/superpowers/specs/2026-12-04-update-watch-design.md` (approved, committed e5394b7). Read it first; its "Design" and "Left to the builder" sections are binding.

## Global Constraints

- Nothing installs or upgrades during development or tests. No `sudo`, no `pacman -S/-U/-Syu`, no `yay -S`, no real `omarchy update`.
- Builders work only in temp homes (`SUMMONR_HOME=$(mktemp -d)`, end with `summonr core stop`). Installing on the owner's real core is the owner's step, via `install.sh`, which the owner reads first.
- Commands never run through a shell; helper scripts are the only place that parses (pacman.log, RSS, dates, digests). Pure `data` steps get no regex/XML/dates.
- The held write is `cmd.write run-update` with `hold: true` and `digest_command: pending-digest` (sorted `checkupdates` + `yay -Qua`, sha256). A changed digest makes permit go `stale` (exit 5).
- The model step is skipped (brief says "news not summarized", lists titles and links) when `gpu-busy` is true or the model is unreachable. The model never changes tiers or files anything; its output is schema-checked.
- Brief shape and wording follow the spec's "Brief shape" block; when nothing is pending: no petition, no notification, brief file still written.
- No petition TTL (global only): add the per-operation TTL gap to `book/src/not-built-yet.md`.
- No commits unless the owner says so.

## Review Focus

1. `checkupdates` exits 2 when nothing is pending (and 1 on error): the helper must turn "nothing pending" into an empty list, and an error into a brief that says the check failed, never into "nothing pending". (Task 1)
2. An Arch news feed that is unreachable or malformed: the brief still goes out, saying news could not be read. (Tasks 1, 3)
3. No Hyprland session (no socket under `$XDG_RUNTIME_DIR/hypr/`): permitting the petition ends `failed` with that reason, nothing else runs. (Task 2)
4. A pending list that changes between filing and permit (stale digest) → exit 5 and the brief from the next run names the new petition. (Task 3)
5. Package names that look like flags or contain odd characters never reach an argv unescaped; helpers take no package names as arguments. (Task 1)

---

### Task 1: Helper scripts and their fixture tests

**Files:** Create `examples/11-update-watch/bin/` with:
- `uw-pending-repo` (wraps `checkupdates`; JSON `{"ok":bool,"packages":[{"name","from","to"}],"error":str|null}`; exit-code 2 = none pending)
- `uw-pending-aur` (wraps `yay -Qua`; same JSON shape)
- `uw-last-upgrade` (reads `/var/log/pacman.log`; JSON `{"at": iso8601|null, "changed": int}` for the last "starting full system upgrade")
- `uw-reboot-pending` (running `uname -r` vs installed `linux` version; JSON `{"running","installed","pending":bool}`)
- `uw-gpu-busy` (JSON `{"busy":bool,"why":[...]}`: llama-server, loom-serve, or a benchmark runner process present)
- `uw-tool-versions` (JSON `{"llama_cpp": {"installed": "b12336", "path": ...}}` from the newest `llama-b*` directory under the configured root)
- `uw-news` (stdin: Arch news RSS text; arg: last-upgrade ISO time; JSON list of posts newer than it, `{title, link, date, text}`)
- `uw-pending-digest` (sha256 of the sorted, concatenated repo + AUR pending lines; prints the hex digest only)
- `uw-open-terminal` (finds the newest `$XDG_RUNTIME_DIR/hypr/*/.socket.sock`, sets `HYPRLAND_INSTANCE_SIGNATURE`, runs `hyprctl dispatch exec -- <terminal> -e omarchy update`; non-zero with a clear message when no session)

Every helper honors `UW_FIXTURES=<dir>`: when set, it reads the recorded command output from `<dir>/<command>.out` and `<dir>/<command>.exit` (and `pacman.log`, `uname`, `news.rss`) instead of running anything. In fixture mode `uw-open-terminal` writes what it would dispatch to `<dir>/dispatched` and exits 0 (or 1 when `<dir>/no-hyprland` exists).

**Interfaces — Produces:** the JSON shapes above (Task 3's ritual reads them via `cmd.read`).

- [ ] **Step 1: Fixtures.** `examples/11-update-watch/fixtures/{none,routine,kernel-news,stale,model-down,checkupdates-error}/` with recorded outputs (use real formats; the kernel-news case includes a `linux` and a `mesa` update and one Arch news post mentioning mesa newer than the last upgrade).
- [ ] **Step 2: Failing tests** `examples/11-update-watch/test_helpers.py` (stdlib `unittest`, runs each helper with `UW_FIXTURES`): `test_none_pending_exit2_is_empty`, `test_checkupdates_error_is_not_empty` (Review Focus 1), `test_routine_list`, `test_last_upgrade_parse`, `test_reboot_pending`, `test_news_newer_than_upgrade_only`, `test_news_malformed` (Review Focus 2: `{"ok":false}` style result, exit 0), `test_digest_order_independent`, `test_digest_changes_with_list`, `test_open_terminal_no_session` (Review Focus 3), `test_odd_package_names` (Review Focus 5: a name like `-rf` or with spaces in fixtures survives as data).
- [ ] **Step 3:** `python3 -B -m unittest examples/11-update-watch/test_helpers.py` → FAIL.
- [ ] **Step 4:** Implement the helpers (Python 3 stdlib unless a two-line sh is clearer).
- [ ] **Step 5:** Tests → PASS.

### Task 2: Config fragment and the launcher command

**Files:** Create `examples/11-update-watch/config.fragment.yaml` (the `commands:` entries: `uw-pending-repo`, `uw-pending-aur`, `uw-last-upgrade`, `uw-reboot-pending`, `uw-gpu-busy`, `uw-tool-versions`, `uw-news`, `pending-digest` as `effect: read`; `notify` and `run-update` as `effect: write`, `run-update` with `digest_command: pending-digest`; programs as absolute paths under `~/.local/share/update-watch/bin/`, with `env:` lists naming exactly what each needs, e.g. `XDG_RUNTIME_DIR`, `WAYLAND_DISPLAY` for `run-update`, `DBUS_SESSION_BUS_ADDRESS` for `notify`).

- [ ] **Step 1:** Write the fragment. `summonr compile` of the Task 3 ritual against a temp home with this fragment must accept it (checked in Task 3).
- [ ] **Step 2:** Add `UW_FIXTURES` to the `env:` lists so the scenario test (Task 4) can point every command at fixtures without a different config. Document that the installed config never sets it.

### Task 3: The ritual

**Files:** Create `examples/11-update-watch/update-watch.yaml`.

Shape (ids are binding, the rest is the builder's): gather steps `pending_repo`, `pending_aur`, `last_upgrade`, `reboot`, `gpu`, `tools` (`cmd.read`); `news_feed` (`http.get_text` `https://archlinux.org/feeds/news/`) then `news` (`cmd.read uw-news` with the feed on stdin); `llama_release` (`http.get_json` the llama.cpp latest-release API); `tiers` (pure `data`: kernel / gpu stack / desktop / routine by the spec's name rules); `judge_news` (model step, only when news is non-empty, `gpu.busy` false; schema `{posts:[{title, manual_step: "before"|"after"|"none", quote}]}`; its failure is caught and the brief says "news not summarized"); `brief` (pure `data` text in the spec's shape); `write_brief` (`file.write_text` to `~/.local/state/update-watch/brief-<date>.md`); `notify` (`cmd.write`, only when something is pending); `file_update` (`cmd.write run-update`, `hold: true`, only when something is pending). Output: `{pending: counts, petition: id|null, brief_path}`.

- [ ] **Step 1: Failing check:** `summonr compile examples/11-update-watch/update-watch.yaml --json` in a temp home with the fragment → currently fails (file missing).
- [ ] **Step 2:** Write the ritual. Use `essence.requests: 1` (the one model call) and a tight token budget.
- [ ] **Step 3:** `summonr compile` → ok; `summonr preview` shows the effects, the held write and the model step.
- [ ] **Step 4:** If a needed feature is missing (e.g. conditional steps, catching one step's failure), stop, report it against `book/src/not-built-yet.md`, and propose the smallest workaround inside the ritual language for the PM to approve. Do not change Summonr's core for it in this task.

### Task 4: Scenario test (offline, end to end)

**Files:** Create `examples/11-update-watch/test_scenarios.py`.

For each fixture dir: temp `SUMMONR_HOME` with the fragment and `UW_FIXTURES`, grants via `summonr allow` (commands, the two HTTP origins served by a local stub that returns `fixtures/*/news.rss` and a canned release JSON, the brief directory under the temp home), model `mock/keyword` or scripted via a drill where the model answer matters. Assertions:
- `none`: no petition, no `notify` call, brief says nothing pending.
- `routine`: one petition, brief counts routine only, no "Needs you".
- `kernel-news`: "Needs you" names the mesa post; "Reboot after"; tiers kernel 1, gpu ≥ 1.
- `stale`: change the fixture list after filing → `summonr petition permit <id>` exits 5.
- `model-down`: brief says news not summarized and lists the post title and link; still one petition.
- `checkupdates-error`: brief says the repo check failed; no petition (Review Focus 1).
- Permit in fixture mode writes `dispatched` with `omarchy update`; with `no-hyprland` the petition ends `failed` (Review Focus 3).

- [ ] **Step 1:** Write the test; run → FAIL until Tasks 1–3 are wired.
- [ ] **Step 2:** Make it pass. Every temp home is stopped and removed.

### Task 5: Install pack, docs, gap

**Files:** Create `examples/11-update-watch/{install.sh,uninstall.sh,README.md}`, `examples/11-update-watch/systemd/summonr-update-watch.{service,timer}` (weekly, `Persistent=true`, `OnCalendar=Sun 10:00`, runs `summonr run update-watch --wait --json`); modify `book/src/not-built-yet.md` (per-operation petition TTL row) and the examples index.

- `install.sh` prints every action and asks once before doing it: copies helpers to `~/.local/share/update-watch/bin/`, merges the fragment into the owner's `config.yaml` only after showing the diff (or prints the fragment for the owner to paste if a merge would be ambiguous), `summonr inscribe`, the exact `summonr allow` lines, enables the timer. No sudo. `uninstall.sh` reverses it.
- README: what it does, what it never does (installs nothing by itself), how to approve, how to read a brief, how to test offline.

- [ ] **Step 1:** Write them. `bash -n` both scripts.
- [ ] **Step 2:** Run `install.sh` against a temp `SUMMONR_HOME` and a temp `XDG_CONFIG_HOME` (systemd steps print only, via `UW_DRY_SYSTEMD=1`), then `uninstall.sh`; nothing left behind.
- [ ] **Step 3:** `cargo test`, `python3 -B scripts/check_offline.py`, both Python test files → PASS.
- [ ] **Step 4:** Report, with one rendered brief from the `kernel-news` scenario.
