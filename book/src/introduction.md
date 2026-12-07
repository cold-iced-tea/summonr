# The Summonr Book

> *This is the problem of all great revelations: their significance so often exceeds the frame of our comprehension. We understand only after, always after. Not simply when it is too late, but precisely because it is too late.*
>
> — R. Scott Bakker, *The Darkness That Comes Before*

**Write exactly what your AI processes do. Summonr makes sure that's all they do.**

That holds for the processes you run through Summonr. If your agent shares your OS user and shell, the wards bind the rituals it runs, not the agent itself ([isolate your agent](start/agent-isolation.md)).

Summonr is a language and a background service (the **core**, listening on Unix socket `core.sock`, mode `0600`) for processes that use large language models. It is **not a library** you embed: your scripts, terminal, and AI agents talk to it over the CLI or MCP (Model Context Protocol), so permission checks, budgets, and approvals run outside the program being checked.

You write a task down once as a **ritual** (a versioned YAML or JSON procedure): which steps are deterministic code, which steps ask a real model for bounded judgment, what tools and scopes it may touch, and the **mana** (the most a run may spend—per Summonr run, not an agent's own chat loop). Summonr enforces those boundaries in code—never in a model's prompt—and writes a signed, hash-chained record of every run that starts.

## How this book is organized

The book unfolds from first run to mastery:

1. **Start, The Asylum, Tutorial, Koans, and By example:** read [What Summonr is](start/what-summonr-is.md) and [Core ideas](start/core-ideas.md), install and run `summonr demo` ([Install](start/install.md)), prove the fundamentals in [The Asylum](asylum/index.md), then walk the 10-chapter [Tutorial](tutorial/index.md) alongside your agent ([For agents](start/for-agents.md), [Isolating your agent](start/agent-isolation.md)), practice in [Koans](koans/index.md), and read complete recipes in [By example](examples/index.md).
2. **The language and Reagents:** plain grammar for [Rituals](language/ritual-format.md), [Types](language/types.md), [Expressions](language/expressions.md), [Templates](language/templates.md), [The `data` standard library](language/data.md), [Schemas](language/schemas.md), [Outcomes](language/outcomes.md), and every [Reagent](reagents/file.md).
3. **The eight schools — built today:** [Conjuration, the art of calling helpers](schools/conjuration/index.md) *(an always-on assistant is next)*; [Abjuration, the study of wards](schools/abjuration/index.md); [Divination, the art of seeing](schools/divination/index.md); [Necromancy, the art of raising the dead](schools/necromancy/index.md); and [Alchemy, the craft of testing and refining](schools/alchemy/index.md).
4. **The eight schools — next:** [Evocation, the art of calling forth](schools/evocation/index.md) *(next — jobs, rites, and `listen` ship today; triggers are next)*; [Enchantment, the craft of imbuing](schools/enchantment/index.md) *(next)*; and [Transmutation, the art of change](schools/transmutation/index.md) *(next — proposals ship today; automated escalation, model → code, and cantrips are next)*.
5. **Reference, Status, and Contributing:** [Core](runtime/core.md), [Configuration](runtime/config.md), [CLI](cli-mcp/cli.md), [MCP](cli-mcp/mcp.md), [What is not built yet](not-built-yet.md), and [Contributing](contributing/architecture.md).
