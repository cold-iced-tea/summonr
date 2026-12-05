# Organizations: the signed org tree

Organization mode turns a single Summonr core into a multi-principal tree rooted at an offline Ed25519 root key. Every human (**summoner**) and agent (**familiar**) is linked to its parent by a signed **charter**, and its effective scope is the live intersection of its own charter and every ancestor's charter up to the root.

Without organization mode, a single-owner core behaves exactly as before.

## What Phase 1 provides

- **Offline root key and client-generated keys.** `summonr key new FILE` generates an Ed25519 key file (mode `0600`, refusing overwrites) without contacting the core. In org mode, the core refuses `operator new` so summoner private keys never live on the core host.
- **Signed charters.** `summonr org charter` builds and signs a version-1 charter (`summonr-charter-v1\0`) linking a summoner or familiar to its parent, key custody (`device`, `token`, or `hosted` for familiars only), optional expiry, sequence number, and scope (either a JSON/YAML scope file or a named role template: `admin`, `reviewer`, `auditor`, `member`).
- **Arrival verification.** `summonr org admit FILE` checks, in order:
  1. `org` matches the pinned root key id (`config/root.pub`);
  2. `seq` is strictly greater than the newest stored `seq` for that principal;
  3. the signature verifies against the root (for top-level summoners) or the parent's newest charter key;
  4. `parent_charter` matches the parent's newest charter hash (or `null` for top-level summoners);
  5. the parent's scope contains the child's scope (exact pattern containment `exact ⊂ prefix* ⊂ *` and existing `Grant::covers` rules);
  6. `custody` is not `hosted` for summoners;
  7. `expires` is absent or in the future;
  8. admitting the charter does not remove the last unexpired full-chain `rpc "*"` (admin) summoner.
- **Activation and anti-lockout.** `summonr org init --key ed25519:...` pins `config/root.pub` and enters `pending` state. `summonr org activate` switches to `active` only when every active operator and familiar has a charter and at least one unexpired summoner's full chain allows `rpc "*"`.
- **Live intersection and fail-closed enforcement.** Once active, RBAC role bindings grant nothing. Every RPC, ritual invocation, and reagent call walks the principal's whole latest charter chain to `"root"`. If any charter in the chain is missing, revoked, expired, or lacks the permission, the call is refused (`org.denied`), naming the first limiting ancestor. Database read errors on `org_state` fail closed.
- **Local-socket signing.** Setting `SUMMONR_SIGNER=KEYFILE` makes the CLI sign every request over the local Unix socket with that key, pinned to `config/core.pub`. Unsigned local-socket requests are refused (`rbac.unsigned_refused`) except `ping`, `identity`, `chain_verify`, and `audit_verify`.
- **Tree inspection.** `summonr org tree` renders the organization tree; `summonr org show NAME` shows the principal's charter chain and each ancestor's scope.

## Standing grants and sessions

Standing grants remain bound to saved ritual content hashes. A charter limits which grants a principal can issue, confirm, withdraw, or use. Held writes recheck the originating principal's live charter before probing or applying the reviewed action.

Live sessions belong to their creating principal. Session methods require their own charter RPC permissions. A bid needs model grants for both the action `call` and the selected `provider/model` under the `model` reagent. Because a live session has no ritual name, the charter must cover ritual `*` and declare those model grants for ritual `*`. A model step in a saved ritual uses that ritual's name. Session inscription also requires `inscribe` and scope for the destination ritual.

## What Phase 1 does not do yet

Phases 2–5 are not built yet (see [What is not built yet](../not-built-yet.md)):

- **No remote client over TLS or external signer** (Phase 2): Phase 1 uses local key files (`SUMMONR_SIGNER`) over the local Unix socket.
- **No out-of-scope requests or approval routing** (Phase 3): out-of-scope calls are refused rather than routed to an ancestor or designated reviewer, and approvals do not yet sign held-action digests.
- **No offline audit verification or subtree recharter** (Phase 4): `signed_acts`, `org verify`, `org export`, signed revocations, and `org recharter` are not built yet.
- **No hardware-token attestation, signed settings, desktop UI, or IdP integration** (Phase 5).
