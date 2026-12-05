# Mana Rename Recheck List (Rule 5)

Status: **COMPLETE** for all rewritten pages (verified against the `mana`-renamed binary on `docs/rewrite` after merging `master`, where `essence:` is now rejected with `Rename essence: to mana:`).

## Completed rechecks

- [x] `README.md` — removed transition note; updated `tidy-note` YAML and bullet to `mana:`; restored real-model `summonr demo`.
- [x] `book/src/start/what-summonr-is.md` — removed `essence` transition caveat.
- [x] `book/src/start/install.md` — restored real-model `summonr demo` with Gemma 4 26B output; uses `mana`.
- [x] `book/src/start/words.md` — removed `essence` transition caveat.
- [x] `book/src/tutorial/index.md` — clean (`mana` / `mana pool`).
- [x] `book/src/tutorial/01-first-ritual.md` — updated YAML, agent prompt, and `rehearse` output to `mana`; re-ran `inscribe`/`rehearse`.
- [x] `book/src/tutorial/02-asking-a-model.md` — updated YAML and agent prompt to `mana`.
- [x] `book/src/tutorial/03-mana.md` — updated YAML, agent prompt, compile error (`mana.requests`), and exhausted output (`mana exhausted: request limit of 2 reached`); re-ran `compile`/`run`.
- [x] `book/src/tutorial/04-grants.md` — updated YAML and `rehearse` output (`mana`, `generation cap ... (mana)`); re-ran `rehearse`.
- [x] `book/src/tutorial/05-petitions.md` — updated YAML to `mana`.
- [x] `book/src/tutorial/06-receipts.md` — updated `record` output (`mana`, `generation cap 2000 (mana)`); re-ran `record`.
- [x] `book/src/tutorial/07-testing.md` — updated YAML to `mana`.
- [x] `book/src/tutorial/08-composition.md` — updated child/parent YAML, agent prompt, and exhausted error (`mana exhausted: in classify-note ...`); re-ran `run`.
- [x] `book/src/tutorial/09-familiars.md` — updated agent prompt and `proposal show` output to `mana`.
- [x] `book/src/language/ritual-format.md` — renamed `essence` row and compile rule to `mana` (added `cleanup_time`).
- [x] `book/src/language/outcomes.md` — removed `essence` parenthetical.
