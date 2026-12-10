# Panels (`summonr-panels`)

Summonr's panels live in their own Cargo workspace under `panels/` so the CLI binary never builds GPUI. Each launch opens one standalone GPUI window (Wayland or X11) meant to be placed by your window manager.

The panels talk to Summonr only through the documented CLI (`summonr … --json`, overridable via `SUMMONR_BIN`). They never open `core.sock` or SQLite directly, and closing a panel never stops work in the core.

## Building and running

```bash
cargo build --manifest-path panels/Cargo.toml --release --locked
./panels/target/release/summonr-panels circle
./panels/target/release/summonr-panels petitions
./panels/target/release/summonr-panels strand <RUN_ID>
```

- Each panel sets its own Wayland app id (`summonr.circle`, `summonr.petitions`, `summonr.strand`) so window managers (such as Hyprland) can place it with rules.
- From `circle`, press `P` to open `petitions`, or select a run/ember and press `Enter` to open it in `strand`.
- Passing no panel name, or an unknown panel name, prints usage and exits `2`.
- Launching without a Wayland or X11 display exits cleanly with a clear error message instead of panicking.
- Polling runs on a background thread every 3 seconds so a slow or stopped core never blocks painting; if the core is unreachable, the window stays open, shows the error in its status line, and recovers on the next poll.

## The nucleus

The circle window draws your home as a small 3D system, using only what exists:

- **You** at the centre, as a turning torus of characters. It turns while anything runs and stills when nothing does.
- **Each familiar on its own orbit.** Its active runs orbit it, and a child run circles its parent as a moon.
- **Petitions.** A pending petition lights the familiar's spoke toward the centre and puts a `?` in the middle.
- **The witness,** when a peer is configured, tethered to the centre.
- **The graveyard,** an endless plain below the centre:
  - Each ended run rests there as an ember, further out the longer ago it ended (on a log scale, so any age fits).
  - Its thread back to whoever ran it fades over a day. The ember dims but never vanishes, because any ended run can be recast.
  - Runs that can be revived (`exhausted`, `cancelled`, `interrupted`) keep a slow pulse.
- **Souls.** When the panel sees a run end between two reads of the core, the run's soul drifts from its familiar down to the plain and lands as its ember. Colour shows the outcome. You can click a soul while it falls.
- **Revoked familiars** leave the orbits. A faded marker on the plain keeps their ended runs attached.

Nothing is drawn for a familiar, run or petition that doesn't exist.

## Plain mode (default)

With no `realm.yaml` present, or whenever `SUMMONR_PLAIN` or `NO_COLOR` is set, the nucleus is plain: familiars appear by name with no realm vocabulary, and the centre is labelled **You**.

## Optional `realm.yaml`

To dress familiars with names and 7×3 character-cell seals, place a `realm.yaml` at `$SUMMONR_HOME/config/realm.yaml` (or `$XDG_CONFIG_HOME/summonr/realm.yaml` when `SUMMONR_HOME` is unset):

```yaml
realm: My Realm
daemons:
  - name: Scribe
    twin: drafts rituals
    familiar: scribe
    motif: [" ▲ ▲ ▲ ", " ╰─☾─╯ ", "  ╱ ╲  "]
adversary:
  name: Adversary
  twin: boundary probe
```

- **Presentation only:** `realm.yaml` is read by `summonr-panels` and ignored by the core. It never grants permissions — authority comes strictly from `summonr allow` and `summonr familiar allow`, and only the owner approves petitions.
- Every `motif` row must be exactly 7 Unicode characters (`chars()`). Unknown keys, duplicate daemon names, and duplicate familiars are rejected.
- If `realm.yaml` is malformed, the circle falls back to plain mode and shows the parse error in its status line rather than crashing or guessing.
- A daemon whose familiar does not exist is not drawn: the realm file dresses familiars, it never invents them. Any familiar not named in `realm.yaml` appears plainly.

## Demo feed (`--demo`)

```bash
summonr-panels circle --demo
```

`--demo` (or `d` in the window) adds invented activity so motion can be previewed before real work is running: runs at work, a petition, and souls falling every few seconds, whose embers age in seconds instead of hours.

- The header shows a **DEMO** mark while it is on.
- Invented items are kept apart from real counts and never change them.

## Keys and motion

| Input | Action |
| --- | --- |
| Drag | Turn the view |
| Shift-drag, or `↑` `↓` | Tilt (never below the plain) |
| `←` `→` | Turn |
| Wheel | Zoom |
| Click | Select the centre, a familiar, a run, an ember or the witness |
| `r` | Reset the view |
| `d` | Toggle demo |
| `Esc` | Clear selection |
| `q` | Close the window |

## Petitions & Proposals (`summonr-panels petitions`)

The petitions panel combines owner decisions in one inbox:

- **Petitions tab:** pending held actions sorted oldest-first, showing the ritual, step, operation, arguments, model reasoning, target digest, and a `hold: model` badge when held by runtime model-taint. Press `a` to permit, `x` to deny, or `s` to open the run's Strand.
- **Proposals tab:** pending ritual drafts and Transmutation revisions (`revises vN`), highlighting `MODEL → CODE` crystallization evidence and replay proof counts, with the full YAML definition. Press `a` to accept (automatically passing `--confirm` when new operations require it) or `x` to reject.
- Press `Tab` to switch tabs, `↑`/`↓` (`k`/`j`) to move, `d` to toggle `--demo`, `r` to refresh, `q` or `Esc` to close.

## The Strand of Fate (`summonr-panels strand [RUN_ID]`)

The strand panel draws one run as a hanging 3D catenary cord in the same character-cell style and camera as the nucleus:

- **Cord, protein folding & fray:** small runs (`≤ 14` beads) hang as an open catenary arc; larger runs automatically fold into a compact 3D helical ribbon with routine code tucked into the core and model judgements, knots, and failures pushed onto the outer surface (`V` toggles folded/extended). Waiting knots (`◇`, apricot) visibly sag; failures split into a 3-fibre rubric **fray**.
- **Domain unfold (`Enter` / `Esc`):** press `Enter` on any bead to unfold its ±4-bead local domain cleanly across the front while dimming the rest of the protein; press `Esc` to zoom back out.
- **Side-by-side compare (`C`):** lays the most recent returned baseline of the same ritual behind the current strand and draws a glowing divergence bridge (`⚡`) at the exact bead where they first part, with token/time/version deltas in the right rail.
- **Beads & outposts:** code steps (dim), model judgement (`◆`, violet, with retry loop-back curls), branches (`⑂`, with faint not-taken stub), child side-strands, and effect tethers out to target outposts anchored to the graveyard shore grid.
- **Scan pulse (`Space` or `Q`):** sends a pulse from root to tip lighting failures, retries, outliers, and waiting knots while dimming routine steps.
- **Keys:** drag to turn, shift-drag or `↑`/`↓` to tilt, wheel to zoom, `←`/`→` to walk beads, `Enter` unfold domain, `C` compare baseline, `V` toggle fold, `F` jump to failure/tip, `K` cycle knots, `E` cycle effect beads, `T` toggle time/token cord weight, `L` toggle flat trace table, `P` open Petitions, `R` reset camera, `d` toggle demo, `q` close.

Set `SUMMONR_REDUCED_MOTION=1` to freeze all animation; souls then do not fall, embers appear where they rest, and the strand scan highlights in place.

Next: [Audit log and evidence](audit-and-evidence.md) · Back to [Divination, the art of seeing](index.md).
