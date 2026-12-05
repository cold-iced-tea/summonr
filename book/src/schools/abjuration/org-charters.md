# Org charters

Organization mode turns a single Summonr **core** (daemon) into a multi-principal tree rooted at an offline Ed25519 root key. Every human (**summoner**) and agent (**familiar**) is linked to its parent by a signed **charter**, and its effective scope is the live intersection of its own charter and every ancestor's charter up to the root.

Without organization mode, a single-owner core behaves as usual.

## How the signed org tree works (Phase 1)

1. **Offline root key and client-generated keys.** Generate Ed25519 keys offline with `summonr key new FILE` (mode `0600`, refuses overwrites). In org mode, the core refuses `operator new` so summoner private keys never live on the core host.
2. **Initialize and sign charters.**
   ```bash
   summonr org init --key ed25519:<ROOT_PUB> --json
   summonr org charter summoner kash --key ed25519:<KASH_PUB> \
     --parent root --template admin --custody device --signing root.key
   summonr org charter familiar codex --key ed25519:<CODEX_PUB> \
     --parent kash --scope codex.json --custody hosted --signing kash.key --expires 30d
   ```
   Role templates are `admin`, `reviewer`, `auditor`, and `member`; custody values are `device`, `token`, or `hosted` (`hosted` is refused for summoners).
3. **Admit charters (`summonr org admit FILE`).** On admission, the core verifies:
   - `org` matches the pinned root key (`config/root.pub`);
   - `seq` strictly increases over the principal's newest stored `seq`;
   - the signature verifies against the root (for top-level summoners) or the parent's newest charter key, and `parent_charter` matches the parent's newest charter hash;
   - the parent's scope contains the child's scope (exact pattern containment `exact ⊂ prefix* ⊂ *` and grant coverage);
   - `custody` is not `hosted` for summoners, and `expires` is absent or in the future;
   - admitting the charter does not remove the last unexpired full-chain `rpc "*"` admin summoner.
4. **Activate (`summonr org activate`).** Transitions `org_state` from `pending` to `active` only when every active operator and familiar has a charter and at least one unexpired full-chain admin exists.
5. **Live intersection and fail-closed enforcement.** Once active, RBAC role bindings grant nothing. Every RPC, ritual run, and reagent call walks the caller's latest charter chain up to `root`. Any missing, revoked, expired, or narrower ancestor refuses the call (`org.denied`) and names the first limiting ancestor. Database read errors on `org_state` fail closed.
6. **Local-socket signing.** Set `SUMMONR_SIGNER=KEYFILE` so the CLI signs every local-socket request (pinned to `config/core.pub`). Unsigned requests are refused (`rbac.unsigned_refused`) except `ping`, `identity`, `chain_verify`, and `audit_verify`.
7. **Inspect the tree.** Run `summonr org tree` or `summonr org show NAME --json`.

## Standing grants and live sessions in org mode

Standing grants remain bound to ritual content hashes; a charter limits which grants a principal may issue, confirm, withdraw, or use. Held writes re-check the originating principal's live charter before probing or applying the action.

Live sessions belong to their creating principal. Because a session has no ritual name, bidding requires a charter covering ritual `*` with `model` reagent grants for both `call` and the selected `provider/model`; inscribing a session also requires `inscribe` and scope for the destination ritual.

## Not built yet (Phases 2–5)

> **Not built yet:** See [What is not built yet](../../not-built-yet.md) for planned org-tree phases:
> - **Phase 2:** remote client over TLS / external signer (Phase 1 uses local `SUMMONR_SIGNER` key files over `core.sock`).
> - **Phase 3:** out-of-scope approval routing and signed held-action approvals.
> - **Phase 4:** offline `org verify`, `org export`, `signed_acts`, signed revocations, and `org recharter`.
> - **Phase 5:** hardware-token attestation, signed settings, desktop UI, and IdP integration.

---

*Replaces `concepts/organizations.md`.*
