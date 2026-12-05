# What Summonr is

**Write exactly what your AI processes do. Summonr makes sure that's all they do.**

Summonr is a language and local runtime for processes that use large language models. You write a task down once as a **ritual** (a versioned YAML or JSON procedure): its inputs, which steps are plain deterministic code, which steps ask a model for judgment, what tools it may touch, and how much it may spend. Summonr enforces those boundaries in its own code—outside the model's prompt—and writes a tamper-evident record of what ran.

## Who this book is for

This book is for deliberate builders who want precise, repeatable processes—not auto-approve over an unconstrained agent. You already know how to write code, read a diff, and test a program before shipping it. Summonr treats an LLM-backed process the same way: typed inputs, explicit permissions, hard budgets, offline tests, and verifiable receipts.

## How Summonr separates judgment from authority

A model is good at reading messy text and proposing a classification or edit. Code is good at arithmetic, validation, permissions, and checking whether a write succeeded. Summonr keeps those two halves separate:

- **Ritual (a saved procedure):** declares inputs, ordered steps, pure `data` computations, bounded model steps with required output schemas, and a return shape.
- **Reagent (a scoped tool family):** built-in capabilities such as `file`, `http`, `git`, `gh`, `mail`, `cmd`, `sight`, `trial`, and pure `data`, plus owner-configured MCP or WebAssembly tools.
- **Grant (standing permission for one ritual):** explicit approval from the owner for one tool within a named scope, bound to the ritual's content hash. Changing a granted ritual pauses its grants until you review and confirm the diff.
- **Mana (the hard ceiling on what a run may spend):** limits on model requests, tokens, cost, wall time, tool calls, and loop items. When a ceiling is reached, the run stops. *(Note: in today's YAML and CLI syntax, mana is still spelled `essence` until the rename lands.)*
- **Petition (a write held for your approval):** any write step marked `hold: true` pauses and waits for your decision. Approval checks that the target has not changed since you reviewed it.
- **Epitaph (a signed receipt):** every finished run appends a signed, hash-chained record to the local **core** (the background service that executes runs and holds state), so anyone with the receipt can verify it was not edited afterward.
- **Familiar (a named agent identity):** an AI agent such as Claude Code, Codex, or Gemini connects over MCP with its own key and can call only the rituals you allowed for it. It cannot widen grants, raise mana, or approve its own petitions.

## Trust escalation

Summonr is built around earning trust in steps rather than turning on full autonomy on day one:

1. **Start with no model and no writes.** Validate a ritual offline (`compile`), preview its effects and missing grants (`rehearse`), and run pure `data` steps.
2. **Add one bounded model judgment.** Constrain its output with a schema, allow it to **abstain** (decline to decide, blocking downstream writes), and test it with offline **drills** (scripted model answers) and **cassettes** (recorded runs replayed offline).
3. **Gate every write behind a petition.** Run with `hold: true` so the model drafts the action and you approve the exact target and arguments.
4. **Measure before you widen.** Run **assays** (labeled test sets with a baseline) to measure accuracy and catch model or provider drift before relaxing a hold or handing a ritual to a familiar.

> **Not built yet:** At the end of the tutorial you will assemble your own named resident familiar—a **vizier**—along with **cantrips** (known fixes you approve for a familiar to apply on its own) and a **mana pool** (a familiar's standing allowance that refills on a schedule). The triggers, persistent familiar host, cantrips, and mana pool are not built yet; see [What is not built yet](../not-built-yet.md).

## Where to go next

- [Install and run `summonr demo`](install.md) to build the binary and watch a held Git commit and receipt verification in one minute.
- [The words](words.md) for one plain gloss per Summonr term.

---

*Replaces `introduction.md` and `getting-started/orientation.md`.*
