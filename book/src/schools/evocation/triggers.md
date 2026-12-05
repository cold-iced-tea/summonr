# Not built yet: triggers

> **Not built yet:** Today every ritual invocation, `job work` batch, and `rite advance` step is started explicitly by a human CLI command or an active MCP session. Scheduled and event-driven triggers are **not implemented** yet.

## What is planned

- **Schedules (cron/timers):** run a pinned ritual on a cadence (for example, a morning brief at 07:00) under its standing grants and mana ceiling, with held writes waiting in your petition queue until you review them.
- **Watches and webhooks:** fire a ritual when a watched folder changes, a Git/GitHub event arrives, or a signed webhook hits `summonr listen`.
- **Always-on familiar host:** a resident familiar that dispatches scheduled rituals and summarizes pending petitions for you without an open terminal session.

## What exists as seeds today

- **[Shared jobs](jobs.md)** already provide durable SQLite work queues with lease recovery.
- **[Rites](rites.md)** already track durable multi-stage state and assumption invalidation.
- **`summonr listen`** already serves signed HTTP ingress for peer cores.

See [What is not built yet](../../not-built-yet.md) for full status.
