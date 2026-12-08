# Panels (`summonr-panels`)

Summonr's panels live in their own Cargo workspace under `panels/` so the CLI binary never builds GPUI. Each launch opens one standalone GPUI window (Wayland or X11) meant to be placed by your window manager.

The panels talk to Summonr only through the documented CLI (`summonr … --json`, overridable via `SUMMONR_BIN`). They never open `core.sock` or SQLite directly, and closing a panel never stops work in the core.

## Building and running

```bash
cargo build --manifest-path panels/Cargo.toml --release --locked
./panels/target/release/summonr-panels circle
```

- The circle window sets Wayland app id `summonr.circle` so window managers (such as Hyprland) can place it with rules.
- Passing no panel name, or an unknown panel name, prints usage and exits `2`.
- Launching without a Wayland or X11 display exits cleanly with a clear error message instead of panicking.
- Polling runs on a background thread every 3 seconds so a slow or stopped core never blocks painting; if the core is unreachable, the window stays open, shows the error in its status line, and recovers on the next poll.

## Plain mode (default)

With no `realm.yaml` present — or whenever `SUMMONR_PLAIN` or `NO_COLOR` is set — the circle runs in **plain mode**:

- Every familiar appears by name in creation order, with no lore glyphs or realm vocabulary.
- The centre is labelled **You** and shows active work and pending petitions waiting for your approval.
- A spoke lights when a familiar's summon holds a pending petition; an unseated (revoked) familiar is shown dimmed as `not yet raised`.

## Optional `realm.yaml`

To dress the circle with named offices and 7×3 character-cell motifs, place a `realm.yaml` at `$SUMMONR_HOME/config/realm.yaml` (or `$XDG_CONFIG_HOME/summonr/realm.yaml` when `SUMMONR_HOME` is unset):

```yaml
realm: My Realm
offices:
  - name: Scribe
    twin: drafts rituals
    familiar: scribe
    motif: [" ▲ ▲ ▲ ", " ╰─☾─╯ ", "  ╱ ╲  "]
adversary:
  name: Adversary
  twin: boundary probe
```

- **Presentation only:** `realm.yaml` is read by `summonr-panels` and ignored by the core. It never grants permissions — authority comes strictly from `summonr allow` and `summonr familiar allow`, and only the owner approves petitions.
- Every `motif` row must be exactly 7 Unicode characters (`chars()`). Unknown keys, duplicate office names, and duplicate familiars are rejected.
- If `realm.yaml` is malformed, the circle falls back to plain mode and shows the parse error in its status line rather than crashing or guessing.
- An office whose familiar does not exist yet (or is revoked) renders dimmed as **unseated** (`not yet raised`). Any familiar not named in `realm.yaml` is appended plainly after the named offices.

## Demo feed (`--demo`)

```bash
summonr-panels circle --demo
```

`--demo` overlays a looping scripted feed so motion and layout can be previewed before real activity is running:

- Every window running with `--demo` shows a visible **DEMO** mark in the header.
- Demo state is kept strictly separate from live counts and never modifies real active-run or petition numbers.

## Keys and motion

| Input | Action |
| --- | --- |
| `1`–`9` | Select a slot (shows a violet focus outline) |
| `0` or `Space` | Select the centre |
| Click | Hit-test any slot or the centre |
| `Esc` | Clear selection |
| `q` | Close the window |

Set `SUMMONR_REDUCED_MOTION=1` to freeze all animation and keep every element at a fixed position.

Next: [Desktop client](desktop.md) · [Audit log and evidence](audit-and-evidence.md) · Back to [Divination, the art of seeing](index.md).
