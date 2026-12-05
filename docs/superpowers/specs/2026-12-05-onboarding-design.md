# Onboarding: a flower that unfolds (design)

Approved by the owner 2026-12-05.

## Why

The owner read the README on GitHub and found the quick-start demo uninspired: "it doesn't really prove anything to me or make me excited about the project". Watching a prompt injection fail is a negative proof. It shows what Summonr stops, not what it is for.

The owner sees Summonr as "easy to learn, hard to master". Onboarding should unfold like a flower, starting very basic, "almost like you're learning a new language". It should borrow from how popular languages onboarded people before AI.

## What we borrow

- **A real win in minute one.** The Go tour and Try Ruby: run something real before any explanation.
- **Build a whole small thing first, then explain how it worked.** Chapter 2 of the Rust Book is a guessing game.
- **One new idea per step,** each building on the last (the Go tour).
- **Learn by fixing broken things.** Rustlings and Ruby Koans; Elm's errors as the teacher.
- **Tiers for mastery.** Rust has the Book, Rust by Example, the Reference and the Rustonomicon. Each reader knows where they stand.

## The unfolding

1. **Minute one: `summonr demo` does real work on the reader's own repo (option A).**
2. **The tour:** the 10-chapter tutorial, one idea per chapter. The "run it before granting and see the refusal" moment moves early.
3. **Your agent builds one (option B).** An early chapter hands the reader's agent a task: write a ritual for the reader. The agent cannot grant itself anything; the reader approves once.
4. **Koans:** small broken rituals the reader fixes. The compiler and refusals do the teaching. Each koan is a ritual plus a drill that checks the fix; no new core feature is needed.
5. **By example:** a cookbook of short, complete rituals.
6. **The deep end ("grimoire"):** org charters, pacts, rites, alchemy, clearly labelled advanced.

## The new demo (option A)

`summonr demo`, run inside any Git repository:

- **Read the history.** It reads the repository's recent history (`git.log`, read-only, granted to that repository only). The default window is the last 7 days, or the last 30 commits if that is fewer; `--since` can override it.
- **Count in code.** Deterministic `data` steps count and group the commits (files touched, authors, conventional-commit types where present). This is shown as code doing code's job.
- **Judge with the model.** One bounded model step judges what mattered and drafts release notes, returning a schema of `{headline, highlights[], fixes[], notes}`.
- **Hold the write.** The draft is written to `RELEASE-NOTES.draft.md` in the repo root as a held write. The reader sees the full text and answers `[y/N]`; Enter declines and nothing is written.
- **Show the bounds as a guarantee, not the show.** A short footer states:
  - what the ritual was allowed to touch: read the log of this repository; write one file, held
  - what it spent (model requests and tokens out of its mana)
  - the receipt, verified
- **Run outside a repository too.** It uses a disposable playground with a small seeded history and says "run this inside one of your own repos to get real notes".
- **Use a real model only.** The existing no-model behaviour stays: setup instructions, exit 8.
- **Touch none of the user's state.** It keeps an ephemeral `SUMMONR_HOME` and cleans up as today. The only possible write is the held draft file, and only after `y`.
- **Script it with `--yes`.** `--yes` approves without prompting, for scripts.
- **Keep the old scenario under a flag.** The prompt-injection, budget-stop and bound-commit scenario moves to `summonr demo --boundaries`, linked as "see the bounds hold under attack".
- **End by pointing to B.** The closing line points to the next step, "now have your agent write one for you", with a link to the agent chapter.

## Non-goals

- No new core concepts. Koans are rituals plus drills.
- No mock model in the demo.
