# Fundamentals review

Date: 2026-12-05. Status: review, for the owner. Scope: the whole crate at `launch/developer-preview` (99aeb3c plus uncommitted gap 7 / update-watch work), before splitting it into containers.

Method: a deterministic dependency map from the source, then three independent read-only reviewers (authority; ritual language and execution; state, evidence and the core daemon). The PM verified the top finding of each by reading the code or reproducing it; those are marked **verified**. Everything else is the reviewer's reading of the code with file:line evidence, not yet reproduced.

## Verdict

The design is sound and most of the load-bearing parts are genuinely solid. The problems are at the edges: a few places where authority follows a *name* instead of *content*, a few where evidence can be broken by timing or rollback, and a handful of places where the language guesses instead of refusing. None needs a redesign. All need fixing before org mode or bots give more principals access, and the structural tangle (one 23k-line `core` with cycles) must be untangled before a crate split.

## What is solid (keep building on it)

- One authority choke point for tools: every `Reagent::call` starts with `authorize`; all nine built-ins, MCP and wasm checked. Grant checks and nonces fail closed.
- Child rituals get the intersection of their own requirements and the parent's grants, and spend from every ancestor's meter; requests are counted at admission, even when the call fails.
- Petitions: atomic claim, snapshot-∩-current grants, digest re-checked inside the write for mail, file, cmd and http.
- `data` operations are really pure (no clock, env, files, randomness; overflow-checked; size-capped; deterministic map order).
- The expression language is small and strict; unknown fields, duplicate clauses and unknown references are errors.
- Replay and simulate authorize before faking; a cassette cannot widen authority.
- Runs end atomically (end event, epitaph, audit row in one transaction); crashed runs are sealed `interrupted`; single writer via `flock`; WAL with `synchronous=FULL`; the audit log has UPDATE/DELETE triggers.
- Keys are 0600 and refused if readable by others; no key material in logs; the `listen` HTTP server is properly bounded.

## Findings, ranked

### Fix first (authority and evidence)

| # | Finding | Where | Status |
|---|---|---|---|
| A1 | **Grants follow a ritual's name, not its content.** A ritual run from a file path gets the grants of the name it declares. An `agent_runner` operator can write `x.yaml` with `ritual: inbox-triage`, drop its `hold:` lines, and run it under the owner's grants. MCP already refuses paths; the owner's own CLI is the owner. Matters most once org mode/RBAC admit other principals. | `core.rs:1050`, `core.rs:1146` → `store.rs:144` | **verified** |
| A2 | Re-inscribing a granted ritual keeps its grants, so a `policy_author` can change a granted ritual's steps without a `security_admin` seeing it. Same root cause as A1: grants are not bound to a hash. | `core.rs:2372-2388`, `2492-2532` | reviewer |
| E1 | **A cancel at the moment a run finishes writes an event after the sealed record; the next start reads that as tampering and refuses all work.** Narrow window (between `cancel`'s status read and its emit), severe result. Fix in SQL: refuse events for an ended summon. | `core.rs:2338-2353`, `core.rs:650`, `epitaphs.rs:333`, `audit.rs:242` | **verified** |
| A3 | Held writes for `git.*`, `gh.*`, MCP, wasm and `cmd.write` without `digest_command` are not bound to what was reviewed: approving a held `git.push` pushes whatever the branch is at approval time. | `reagent.rs:799-815`, `petitions.rs:282` | reviewer |
| A4 | `trial.run` is labelled a read but runs repository code, so `simulate_ritual` (the "safe dry run") executes the repo's test command, which an agent may have written. | `trial_reagent.rs:13`, `io.rs:121` | reviewer |
| A5 | Live sessions call the backend directly: no reagent check, a caller can raise its own essence (`imbue`), sessions have no owner, and a missing usage report never trips the token limit. | `sessions.rs:401`, `249-266`, `449-456` | reviewer |
| A6 | A step's `hold:` may reference model output, so a prompt injection setting `needs_review: false` removes the approval step. | `validate.rs:746-766` | reviewer |
| E2 | Grant and revoke report success when the write failed, and their audit row is a separate transaction (31 of 36 audit sites are). A crash between them changes authority with no record. | `core.rs:2638-2652`, `2746-2756`, `audit.rs:191` | reviewer |
| E3 | Deleting a run row passes verification (`not_checkable`, ok stays true); rolling the database back or truncating the tail is undetectable without a witness/TSA. Docs should say so; prune should leave tombstones. | `epitaphs.rs:290`, `512-524`, `audit.rs:717` | reviewer |

### Fix soon (robustness and the language)

- **L1 verified:** a valid ritual fails at run time when a `decimal` field holds a whole number (`score: 1 > 0.5` → "ordering requires two integers…"). Any model answering `1` hits it. `expr.rs:377-391`.
- L2: `essence.requests: 0` is only enforced at run time; compile accepts a reachable model step. `validate.rs`.
- L3: templates silently stringify null and objects (`"null"`, JSON); a null mid-path silently yields null. Both are guesses. `template.rs:92`, `expr.rs:401`.
- L4: replay does not report unused recorded calls, does not record failed attempts, and with `parallel > 1` can hand recorded answers to the wrong item. `io.rs:367`, `409-433`, `cassette.rs:114`.
- E4: one `Mutex<Connection>` with `.lock().unwrap()` at 206 sites and no `panic = "abort"`: one panic under the lock and the core serves nothing.
- E5: migrations are unversioned (no `user_version`), and one drops tables outside a transaction. `core.rs:501-530`, `3304-3324`.
- E6: `chain_verify` holds the database lock over the whole chain, blocking every run (also at boot).
- Fail-open leftovers: an unparseable time or cost limit means "no limit" (`exec.rs:50`); corrupt pact local limits mean none (`calls.rs:267`); a bad `petition_ttl` means never expire; startup verify skips on SQL error (`audit.rs:243`).
- Smaller: key file write is not atomic (`keys.rs:351`); pact totals can be overrun by concurrent calls; attune probes are unbounded in number; petition approval runs the digest probe before re-checking grants; docs and code disagree on `steps.ID`; `format`/`--format` lacks its paired grammar test.

## Structure

Module sizes and dependencies (lines; `src/`): `core` 23,078 (34% of the crate; depends on 30 modules), `ritual` 6,378, `reagents` 5,365, `cli` 3,931, `exec` 3,781, `mcp` 2,664, `backend` 2,137, `grammar` 2,114. Cycles: `core ↔ exec` (exec uses Core as event sink, fences, RBAC), `ritual ↔ reagent`, `reagent ↔ records`; `util → backend/reagents/keys` (config validation); `link → cli`. `core ↔ backend` and `core ↔ reagents` exist only in tests. Already independent: `grammar`, `schema`, `requests`, `outcome`, `cancel`, `ipc_frame`, `tls`.

Duplicated logic that can drift: the `each` spec is parsed in four places (`parse.rs:329`, `validate.rs:1042`, `lint.rs:114`, `plan.rs:261`). The largest functions: `exec.rs` `operation` (~480 lines), `model`, `each` (~450).

## Containers (proposal)

Product and code, as the owner asked (2026-12-05: "both for sure").

**Crates** (a Cargo workspace; arrows are the only allowed dependencies, downward):

```
summonr (bin: cli, workbench, tui)
  ├─ summonr-conduits   mcp, listen, link, io; later bot channels
  ├─ summonr-alchemy    cassette, drill, assay/eval, touchstone, attune, drift; later transmute
  └─ summonr-runtime    exec, plan, sessions, jobs, run lifecycle
        ├─ summonr-authority   reagent checks, grants, rbac, operators, familiars, org charters, petitions, pacts
        ├─ summonr-grimoire    grammar, ritual, schema, expressions, pure/stdlib, rite, compile/inscribe
        ├─ summonr-backends    backend, command_backend, cancellable_http
        └─ summonr-evidence    store, epitaphs, audit, witness, tsa, keys, records
              └─ summonr-base  outcome, requests, ipc_frame, rpc, cancel, util (minus config validation)
```

Breaking the cycles: a `RunSink` trait in evidence/store so `exec` stops importing `Core`; config validation moves up out of `util`; `link` stops calling `cli::core::connect_core`; the test-only edges move into integration tests. `authority` must not depend on `alchemy` or `conduits`: the smallest, most audited crate sits lowest.

**Product:** command groups and book sections matching the crates: *grimoire* (writing rituals), *authority* (grants, familiars, org, petitions), *alchemy* (record, replay, drill, assay, attune, later transmute), *conduits* (mcp, listen, link). Every existing command keeps its spelling; groups are added for discovery in `summonr help` and the book.

## Proposed order

1. **Fix first, before org mode ships:** A1+A2 (bind grants to ritual hash; refuse path targets for non-owner callers), E1 (no events after the epitaph, enforced in SQL), A6 (`hold` may not depend on model output), A3 (digest git/gh, refuse unbound holds unless opted in), A4 (`trial.run` becomes an exec effect), A5 (session owner, tighten-only imbue, exec's model checks), E2 (mutation + audit in one transaction).
2. **Then the language and robustness list** (L1–L4, E3–E6, fail-open leftovers).
3. **Then the restructure:** commit in-flight work, break the cycles in place (still one crate, tests green at each step), then split crates bottom-up (`base`, `evidence`, `grimoire`, `authority`, …), then the product groups.

Org-tree phase 1 (in progress) should land first, since it touches the same authority code, but its Task 6 (the owner turning org mode on for real) should wait for step 1.
