# `http` reagent

Scoped HTTP operations against explicitly granted origins (`scheme://host[:port]`). Redirects are refused so a server cannot bounce a granted request to another origin or internal host. Responses are size-bounded and time-bounded.

## Operations

| Operation | Effect | Purpose |
| --- | --- | --- |
| `http.get_text` | read | GET bounded UTF-8 text from an explicitly granted origin; redirects refused. |
| `http.get_json` | read | GET and parse bounded UTF-8 JSON from an explicitly granted origin; redirects refused. |
| `http.post` | write | Authenticated HTTP POST to an explicitly granted origin; redirects refused. |
| `http.put` | idempotent write | Authenticated idempotent HTTP PUT to an explicitly granted origin; redirects refused. |
| `http.patch` | write | Authenticated HTTP PATCH to an explicitly granted origin; redirects refused. |
| `http.delete` | idempotent write | Authenticated idempotent HTTP DELETE to an explicitly granted origin; redirects refused. |

## Grant scope keys

- Required `on`: `on: {origin: ORIGIN}` (for example `https://api.github.com`).
- Destination `into`: must be empty.

```bash
summonr allow my-ritual --from http --select get_json --on origin=https://api.github.com
```

## Held-write binding

All four write operations (`http.post`, `http.put`, `http.patch`, `http.delete`) have a target-binding adapter: Summonr probes the resource digest/ETag when held and re-checks it at permit time before sending the write.

Next: [`git`](git.md) · See [Configuration and providers](../runtime/config.md).

---

*Replaces `reference/http.md`.*
