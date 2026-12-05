# Evocation, the art of calling forth

Evocation is how rituals coordinate multi-step work and fire in response to queues, workflows, and external events. Every evoked run still obeys the same grants, mana ceilings, and held-write petitions as a manual invocation.

## Built today

- **[Shared jobs](jobs.md):** durable multi-worker batch queues (`job`/`queue`) with atomic SQLite leases, restart recovery, and explicit retries (compute-only).
- **[Rites](rites.md):** multi-stage DAG workflows (`rite`/`workflow`) with `owner`, `touchstone`, and `assay` gates and assumptions that reopen downstream stages when falsified.
- **Signed peer ingress (`summonr listen`):** accepts signed HTTP requests from pinned remote cores for pacts, reliquaries, and witnessing.

## Next (not built yet)

- **[Triggers, schedules, watches, and webhooks](triggers.md)** — firing rituals automatically on cron schedules, file/repo changes, or signed webhooks without a human invoking them manually.
