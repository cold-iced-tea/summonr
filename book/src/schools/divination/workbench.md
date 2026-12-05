# Workbench, observer, and desktop

Summonr ships three interactive clients—all thin clients over the same local **core** (`core.sock`). Closing any of them never stops accepted work.

## Command workbench (`summonr` / `summonr console`)

Running `summonr` with no arguments opens the terminal workbench: a live run board above an interactive command prompt where you omit the `summonr` prefix (`rituals`, `inspect NAME`, `run NAME --arg ... --wait`, `petition`, `record ID`). Both keyword and flag spellings work; up to 8 ordinary commands run concurrently alongside a reserved slot for `stop`.

| Key | Action |
| --- | --- |
| `F1` | Key guide |
| `F2` | Switch live status / static ritual plan (`inspect NAME`) |
| `F3` | Cycle pinned run (up to 100 active + 50 recent ended) |
| `F4` | Toggle panels |
| `F5` | Switch run board / detailed instrument |
| `F6` / `Esc` | Open next pending petition / close overlay |
| `F7` | Open selected run's execution path beside recorded ledger evidence |
| `Ctrl-C` / `Ctrl-D` | Clear prompt (never cancels daemon work) / exit workbench |

Foreground servers (`core` without subcommand, `mcp`) must still be launched in their own terminal.

## Observer (`summonr scry` / `summonr watch`) and daemon panel

`summonr scry` opens a read-mostly terminal observer showing active and recent summons, **mana gauges**, batch progress, and live event ledgers (subscribed over `core.sock`):

| Key | Action |
| --- | --- |
| `j` / `k`, `g` / `G` | Select summon |
| `1` / `2` / `3` / `4` or `Tab` | Switch Ledger / Result / Authority / Full record |
| `f` / `z` | Follow latest ledger entries / zoom selected summon |
| `d` / `?` | Open Vigil daemon panel (`summonr daemon` / `summonr panel`) / key guide |
| `b` | Banish (`stop`) selected summon (press twice to confirm) |
| `q` / `Esc` | Close overlay or leave observer (work continues) |

From the CLI, inspect or control runs directly with `summonr list` (`circle`), `summonr history` (`graveyard`), `summonr wait ID` (`await`, with `within 5m` exiting `7` on timeout without stopping the run), `summonr logs ID` (`ledger`), `summonr record ID` (`elegy`), and `summonr stop ID` (`banish`).

## Desktop client (`./desktop/run`)

The optional GPUI desktop client runs on Linux (Wayland or X11 with Vulkan) and talks to the same local core and `SUMMONR_HOME` (build with `cargo build --manifest-path desktop/Cargo.toml --locked` or launch via `./desktop/run`):

- **Console and run oversight:** start saved rituals or rites, search up to 1,000 active and 1,000 ended top-level runs (`/`), review and approve/deny held petitions (**Review actions**), and inspect/save familiar-proposed rituals (**Workflows and tools → Proposed workflows**).
- **Laboratory:** read-only side-by-side comparison of assay series and recent runs; run simulated single-case trials or full simulated assays and overlay matching ritual hashes.
- **Orrery:** noon-to-noon timeline dial showing active runs and pending petitions over time.
- **Window design:** rituals and rites can declare an optional top-level `window:` block (`layout: banner | sidebar`, `title`, `by`, `accent`, `masthead`) that is versioned with the definition.

Next: [Audit log and evidence](audit-and-evidence.md) · Back to [Divination, the art of seeing](index.md).

---

*Replaces `guides/workbench.md` and `guides/observer.md`.*
