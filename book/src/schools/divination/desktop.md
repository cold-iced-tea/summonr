# Desktop client

The optional GPUI desktop client runs on Linux (Wayland or X11 with Vulkan) and talks to the same local **core** (`core.sock`) and `SUMMONR_HOME` (build with `cargo build --manifest-path desktop/Cargo.toml --locked` or launch via `./desktop/run`). Closing it never stops accepted work.

- **Console and run oversight:** start saved rituals or rites, search up to 1,000 active and 1,000 ended top-level runs (`/`), review and approve/deny held petitions (**Review actions**), and inspect/save familiar-proposed rituals (**Workflows and tools → Proposed workflows**).
- **Laboratory:** read-only side-by-side comparison of assay series and recent runs; run simulated single-case trials or full simulated assays and overlay matching ritual hashes.
- **Orrery:** noon-to-noon timeline dial showing active runs and pending petitions over time.
- **Window design:** rituals and rites can declare an optional top-level `window:` block (`layout: banner | sidebar`, `title`, `by`, `accent`, `masthead`) that is versioned with the definition.

## Tracking runs from the CLI

From the CLI, inspect or control runs directly with `summonr list` (`circle`), `summonr history` (`graveyard`), `summonr follow ID` (`tail`), `summonr wait ID` (`await`, with `within 5m` exiting `7` on timeout without stopping the run), `summonr logs ID` (`ledger`), `summonr record ID` (`elegy`), and `summonr stop ID` (`banish`).

Next: [Audit log and evidence](audit-and-evidence.md) · Back to [Divination, the art of seeing](index.md).
