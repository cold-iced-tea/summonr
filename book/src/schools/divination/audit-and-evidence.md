# Audit log and evidence

Summonr maintains two cryptographically linked, append-only chains in SQLite (`state/summonr.db`), both signed by the **core's** persistent Ed25519 identity key (`summonr identity`):

1. **Administrative & execution audit log (`audit_log`):** hash-chained (`SHA-256`) and Ed25519-signed (`summonr-audit-v1`) entries protected by SQLite `BEFORE UPDATE` and `BEFORE DELETE` immutability triggers. Records config boot anchors (`config.loaded` with SHA-256 of `config.yaml`), every finished summon (`summon.finished`, cross-anchored to its epitaph), every RBAC/org denial, and every governance mutation (`ritual.inscribed`, `grant.added/revoked`, `operator.*`, `audit.export`, `elegy.pruned`).
2. **Execution receipts (`epitaphs`):** every run that starts commits a fingerprint-only Ed25519-signed **epitaph** in the same SQLite transaction as its `summon.end` event—regardless of outcome (`returned`, `abstained`, `exhausted`, `failed`, `invalid`, `cancelled`, `unverified`, `interrupted`, `drifted`). Petition decisions append their own sealed entries. Epitaphs also form a Merkle tree (`epitaph_merkle_root`) that can be anchored to peer cores (`summonr witness`) or RFC 3161 Time-Stamping Authorities (`summonr witness tsa`).

## Fail-closed startup verification

Every time the core opens its database, it verifies **both** `audit_log` and `epitaphs` before serving requests. `audit verify` also checks that every run epitaph has a matching `summon.finished` cross-anchor in `audit_log`, so truncating the tail of `audit_log` across any finished run fails verification. Trailing admin-only rows appended after the last `summon.finished` (or simultaneous truncation of both `audit_log` and `epitaphs`) have no in-DB cross-anchor and still require an external anchor (`summonr chain mark`, peer `witness`, or RFC 3161 TSA). If an offline attacker bypasses SQLite triggers and alters or deletes any row, the core enters a fail-closed `storage_error` state, refusing operational RPCs while keeping `audit verify` readable to pinpoint the tampered sequence number.

## Verify, export, and prune

```bash
# Verify local chains (exit 0 on pass, exit 15 on tamper)
summonr audit verify --json
summonr verify --json

# Export for SIEM ingestion (NDJSON + trailing signed manifest) or offline audit bundle
summonr audit export --format ndjson
summonr audit export ./evidence.bundle.json --format json
summonr audit export ./q4.bundle.json --arg from=1767225600000 --arg to=1775001600000

# Offline verification by an external auditor (no core or DB access needed)
summonr audit verify-bundle ./evidence.bundle.json --key ed25519:<CORE_PUBLIC_KEY>

# External anchoring against whole-database rollback or tail truncation
summonr chain mark
summonr receipt export 1 50 slice.json
summonr verify slice.json

# Chain-preserving retention pruning (removes old plaintext summons/events/salts; keeps epitaphs & audit_log)
summonr audit prune --arg days=90 --dry-run
summonr audit prune --arg days=90
```

`audit verify-bundle` re-verifies the bundle envelope signature and hash, every `audit_log` entry's signature, hash, and `seq`/`prev_hash` continuity, and every epitaph's signed link, body digest, `seq`/`prev` chain continuity (allowing a non-initial starting entry when `from` is set), and `epitaph_merkle_root`.

`audit prune` skips any summon that still has a pending petition and records an `elegy.pruned` entry in `audit_log`.

Next: [Necromancy, the art of raising the dead](../necromancy/index.md).
