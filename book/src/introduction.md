# The Summonr Book

**Write exactly what your AI processes do. Summonr makes sure that's all they do.**

Summonr is a language and a local daemon (the **core**, listening on Unix socket `core.sock`, mode `0600`) for processes that use large language models. It is **not a library** you embed: your scripts, terminal, and AI agents talk to it over the CLI or MCP (Model Context Protocol), so permission checks, budgets, and approvals run outside the program being checked.

You write a task down once as a **ritual** (a versioned YAML or JSON procedure): which steps are deterministic code, which steps ask a real model for bounded judgment, what tools and scopes it may touch, and the **mana** (the most a run may spend—per Summonr run, not an agent's own chat loop). Summonr enforces those boundaries in code—never in a model's prompt—and writes a signed, hash-chained record of every run that starts.

## Where to start

- **New to Summonr?** Read [What Summonr is](start/what-summonr-is.md), [Install and `summonr demo`](start/install.md), and [The words](start/words.md).
- **Are you an AI agent helping a human?** Read [For agents (`AGENTS.md`)](start/for-agents.md) first.
- **Ready to build?** Follow [Tutorial: build your vizier](tutorial/index.md) (Chapters 1–10), then [After the tutorial: trust escalation](after-the-tutorial.md).

## Reference

- **Language:** [Ritual format](language/ritual-format.md), [Types](language/types.md), [Expressions](language/expressions.md), [Templates](language/templates.md), [The `data` standard library](language/data.md), [Schemas](language/schemas.md), [Outcomes and exit codes](language/outcomes.md).
- **Reagents:** [`file`](reagents/file.md), [`http`](reagents/http.md), [`git`](reagents/git.md), [`gh`](reagents/gh.md), [`mail`](reagents/mail.md), [`cmd`](reagents/cmd.md), [`sight`](reagents/sight.md), [`trial`](reagents/trial.md), [MCP](reagents/mcp.md), [WebAssembly](reagents/wasm.md).
- **Runtime:** [Core](runtime/core.md), [Configuration](runtime/config.md), [Attune](runtime/attune.md), [Sessions](runtime/sessions.md), [Jobs](runtime/jobs.md), [Rites](runtime/rites.md), [Pacts](runtime/pacts.md), [Reliquary](runtime/reliquary.md), [Workbench, observer, and desktop](runtime/workbench.md).
- **Alchemy & Governance:** [Drills](alchemy/drills.md), [Cassettes](alchemy/cassettes.md), [Assays](alchemy/assays.md), [Experiments](alchemy/experiments.md), [Authority](governance/authority.md), [RBAC](governance/rbac.md), [Org charters](governance/org-charters.md), [Audit log](governance/audit-and-evidence.md), [What Summonr does not claim](governance/limits.md).
- **CLI & MCP:** [CLI reference](cli-mcp/cli.md), [MCP reference](cli-mcp/mcp.md), [What is not built yet](not-built-yet.md), [Contributing](contributing/architecture.md).
