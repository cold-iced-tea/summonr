# What Summonr is

> *You thought, as a boy, that a mage is one who can do anything. So I thought, once. So did we all. And the truth is that as a man's real power grows and his knowledge widens, ever the way he can follow grows narrower: until at last he chooses nothing, but does only and wholly what he must do.*
>
> — Ursula K. Le Guin, *A Wizard of Earthsea*

**Write exactly what your AI processes do. Summonr makes sure that's all they do.**

Summonr is a language and a background service (the **core**, listening on Unix socket `core.sock`, mode `0600`) for processes that use large language models. It is **not a library** you embed: your scripts, terminal, and AI agents talk to it over the CLI or MCP (Model Context Protocol), so permission checks, budgets, and approvals run outside the program being checked.

## Who it is for

Summonr is built for deliberate builders and security-minded operators who want precise, repeatable AI processes—not auto-approve over an unconstrained agent. You keep deterministic work (parsing, counting, sorting, checked arithmetic) in pure code, put model judgment behind a JSON schema, and widen permissions only when evidence justifies it.

## How it works

You write a task down once as a **ritual** (a versioned YAML or JSON procedure). Summonr enforces four boundaries in code:

- **Reagents (scoped tool families):** every non-pure tool (`file`, `http`, `git`, `gh`, `mail`, `cmd`, `sight`, `trial`, MCP, WebAssembly) is deny-by-default and requires an explicit **grant** (your permission for one ritual to use one tool on one target), bound to the ritual's content hash.
- **Mana (the hard ceiling on what a run may spend):** per-run limits on model requests, tokens, cost, wall time, tool calls, and loop items. When a ceiling is reached, the run stops. **This caps the rituals Summonr runs, per run; it does not cap an agent's own model spending.**
- **Petitions (held writes):** mark a write step `hold: true` and the run pauses that action until you inspect its full arguments and digest and permit or deny it.
- **Epitaphs (signed receipts):** every run **that starts**—regardless of outcome—appends a hash-chained record signed with this core's local Ed25519 key (generated on first start).

## Trust escalation

Summonr is designed for **trust escalation**:

1. **Start with pure code and zero grants.** Compile and rehearse offline; prove a ritual cannot call a model with `mana.requests: 0`.
2. **Add grants and one bounded model judgment.** Watch an ungranted run fail (exit `4`) before issuing a grant, constrain model replies with a JSON schema, allow abstention, and connect an agent over MCP (Model Context Protocol) as a named **familiar** (an agent identity with its own Ed25519 key).
3. **Hold writes, inspect receipts, and test offline.** Approve held writes from their raw arguments and digests, verify receipts, and run offline drills, cassettes, and assays before widening authority.

> **Not built yet:** Scheduled triggers, an always-on assistant, persistent familiar memory, **cantrips** (approved fixes a familiar can apply on its own), and a recurring **mana pool** across runs are not built yet. Today Chapter 10 builds your first familiar (a named familiar with its own key and an allowlist of rituals over MCP); see [What is not built yet](../not-built-yet.md).

## Where to go next

- [Core ideas](core-ideas.md) — philosophy, how the nouns fit together, and confusing pairs (reagent vs. rite, grant vs. petition).
- [Install and `summonr demo`](install.md) — build the binary and run `summonr demo` on your own Git repository.
- [The Asylum](../asylum/index.md) — seven gated trials that prove the fundamentals before the tutorial.
- [The words](words.md) — plain glosses for every Summonr term.
- [Isolating your agent](agent-isolation.md) — how to run an agent as a separate OS user or MCP-only.
- [Tutorial: build your first familiar](../tutorial/index.md) — ten short chapters from zero-model code to a named familiar over MCP.
