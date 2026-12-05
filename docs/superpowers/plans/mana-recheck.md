# Mana Rename Recheck List (Rule 5)

Design rule 5: write `mana` for today's `essence` from the start, and record every place that must be re-checked once the `essence` -> `mana` rename lands in code.

## Pages written so far

1. **`README.md`**
   - Introduces **mana** (per-run ceiling) with the note that today's YAML/CLI still spells it `essence:` (`essence: {requests: 1, tokens: 8000, time: 2m}` in the worked example). Update the YAML snippet and remove the transition note once the rename lands.
2. **`book/src/start/what-summonr-is.md`**
   - Introduces `mana` (the hard ceiling on what a run may spend) and notes that today's YAML/CLI spelling is still `essence` until the rename lands. Remove the temporary `essence` caveat once the code accepts `mana`.
2. **`book/src/start/install.md`**
   - No `essence:` YAML snippets yet; re-check if any output from `summonr demo` changes wording when the rename lands.
3. **`book/src/start/words.md`**
   - Defines **mana** as the primary term (with a note that current YAML/CLI still uses `essence`), defines **mana pool** (not built yet), and uses `mana` in the `exhausted` outcome row. Remove the `essence` transition note and verify CLI/JSON field names (`essence` -> `mana`) once the rename lands.
4. **`book/src/tutorial/index.md`**
   - Introduces `mana` and `mana pool` (not built yet).
5. **`book/src/tutorial/01-first-ritual.md`**
   - `essence: {requests: 0, ...}` in YAML, `rehearse` output (`essence ...`), and prose transition note. Update YAML, re-run `compile`/`rehearse`, and drop transition note once renamed.
6. **`book/src/tutorial/02-asking-a-model.md`**
   - `essence: {requests: 1, ...}` in YAML. Update YAML once renamed.
7. **`book/src/tutorial/03-mana.md`**
   - `essence:` in YAML, compile error (`essence.requests`), exhausted output (`essence exhausted: request limit of 2 reached`), and prose transition note. Re-run all commands and update outputs once renamed.
8. **`book/src/tutorial/04-grants.md`**
   - `essence:` in YAML and `rehearse` output (`essence ...`, `generation cap ... (essence)`). Re-run `rehearse` and update YAML once renamed.
9. **`book/src/tutorial/05-petitions.md`**
   - `essence:` in YAML. Update YAML once renamed.
10. **`book/src/tutorial/06-receipts.md`**
    - `record` output shows `essence {...}` and `generation cap 2000 (essence)`. Re-run `record` once renamed.
11. **`book/src/tutorial/07-testing.md`**
    - `essence:` in YAML. Update YAML once renamed.
12. **`book/src/tutorial/08-composition.md`**
    - `essence:` in child/parent YAML and exhausted error (`essence exhausted: in classify-note ...`). Update YAML and re-run once renamed.
13. **`book/src/tutorial/09-familiars.md`**
    - `proposal show` output displays `essence:` in the core review block and proposed YAML. Re-run `proposal show` once renamed.
14. **`book/src/language/ritual-format.md`**
    - Top-level field table lists `essence` (with `mana` gloss) and `essence.requests: 0` compile rule. Rename key to `mana` once code lands.
15. **`book/src/language/outcomes.md`**
    - `exhausted` outcome row notes `mana` (`essence`). Drop `essence` parenthetical once renamed.

## Existing pages not yet rewritten (40 pages still use `essence`)

Every page marked `essence_term` in `docs/superpowers/plans/2026-12-05-docs-inventory.md` (including `README.md`, `concepts/essence.md`, `reference/ritual-format.md`, `reference/config.md`, `reference/outcomes.md`, `reference/capabilities.md`, `guides/*`, `examples/*`, `governance/*`) still uses `essence` and will be migrated as each section is rewritten.
