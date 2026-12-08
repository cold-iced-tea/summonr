# Divination, the art of seeing

> *The truth may be stretched thin, but it never breaks, and it always surfaces above lies, as oil floats on water.*
>
> — Miguel de Cervantes, *Don Quixote*

Divination is how you watch live runs, inspect what the core is doing, and verify that nothing in your records was altered after the fact. Closing any client never stops work in the core.

## Built today

- **[Panels (`summonr-panels`)](panels.md):** standalone GPUI circle window (`summonr-panels circle`), plain mode, optional `realm.yaml` presentation, labelled `--demo` feed, and `SUMMONR_REDUCED_MOTION=1`.
- **[Desktop client](desktop.md):** the GPUI desktop client (Console, Laboratory, Orrery) and CLI trackers (`list`/`circle`, `follow`/`tail`, `wait`/`await`).
- **[Audit log and evidence](audit-and-evidence.md):** dual Ed25519 hash chains (`audit_log` + `epitaphs`), fail-closed startup verification, `summonr verify`, `summonr audit verify/export/verify-bundle/prune`, `summonr chain mark`, peer `witness`, and RFC 3161 TSA timestamping.

## Next (not built yet)

- **Pruned-row tombstones** (distinguishing intentional `audit prune` from deleted rows) and **atomic audit writes** for config loads/exports/refusals — see [What is not built yet](../../not-built-yet.md).
