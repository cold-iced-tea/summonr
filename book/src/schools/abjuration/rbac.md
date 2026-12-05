# Operators and RBAC

For multi-operator environments, Summonr enforces **dual-layer authorization**:

1. **Actor-level RBAC** controls *who* may call an administrative RPC or invoke a reagent operation (`read` vs. `write`).
2. **Ritual-level standing grants** control *what* specific paths, hosts, or repos a ritual may touch.

Both layers must allow an action for it to run.

## Built-in roles

Operator RPC access is a fixed allow-list per built-in role (custom roles add least-privilege **reagent** permissions without expanding built-in RPC access):

| Role | Reagent management | Ritual management | Execution | Governance & audit |
| --- | --- | --- | --- | --- |
| `admin` | Full (`*`) | Full (`*`) | Full (`*`) | Full (`*`), operator & RBAC management |
| `policy_author` | Manage reagents & grants; read-only reagent calls | `inscribe`, `compile`, `rehearse`, `drill`, `assay` | Dry-run / rehearsal only (no live `run`) | Read-only |
| `agent_runner` | Execute granted reagents allowed by role | Read-only | `run`, `stop`, `revive`, `rite start`, `job` | Read-only |
| `reviewer` | None | Read-only | `petition permit/deny`, `pact agree/decline/accept/reject` | Separation-of-duties approval gate |
| `auditor` | None | Read-only | None | `audit list/verify/export`, `verify`, `epitaph_prove` |
| `security_admin` | Manage grants, familiars, peers, RBAC bindings | Read-only | None | `operator`, `rbac`, `allow`/`disallow`, `audit prune` |

## Pre-execution reagent guard

Before any reagent operation executes (and before target digesting, petition filing, fencing, or `sight.read_image`), Summonr checks the caller's live active role bindings in SQLite:

- `pure` and `read` operations require `read` permission; all write/exec effects require `write` permission.
- Under RBAC, ritual model steps and live session bids require `write` permission on both `model.call` and the selected model (e.g. `model.ollama/qwen3:4b`). A denied bid spends zero request mana.
- **Immediate revocation:** revoking an operator or role takes effect immediately, even mid-run. Every denial logs a signed `rbac.reagent_denied` row to `audit_log` and aborts with zero side effects.

## Strict enforcement and separation of duties

Enable strict signing and independent review in `config.yaml`:

```yaml
rbac:
  enforce: true                        # refuse unsigned local-socket requests (`rbac.unsigned_refused`)
  require_independent_reviewer: true   # block self-approval of petitions (`rbac.self_approval_refused`)
```

## Operator commands

```bash
summonr operator new alice policy_author
summonr operator new bob reviewer
summonr operator add dave security_admin --key ed25519:...
summonr operator list --json
summonr operator revoke alice
```

Operator names are never reused after revocation. *(In organization mode, signed [org charters](org-charters.md) replace RBAC role bindings.)*

---

*Replaces `governance/access-control.md`.*
