# The signed org tree: summoners, familiars and delegated scope

Status: design, 2026-12-04. Owner decisions are marked **(owner)**; the designer's calls are marked **(call)**.
Nothing here is built.

## Why

Summonr is to be sold to organizations. An organization needs several people on one Summonr, each with what
they may do, each with agents of their own, and a record nobody can quietly rewrite. The owner's words: humans
should be gated the way agents are. A new hire gets a key with a narrow starting scope. They can set permissions
only for the people and agents under them, and only within their own. Their manager, or a dedicated reviewer,
checks what falls outside their scope, as a second pair of eyes. As trust builds, their scope grows.

## What exists today

The design builds on these; it does not replace them.

| Piece | Where | What it gives |
| --- | --- | --- |
| Operators: human or service identities with Ed25519 keys and one role | `src/core/operators.rs`, table `operators` | Humans who sign their requests |
| RBAC: built-in and custom roles, `(resource_type, pattern, action)` permissions, actor bindings | `src/core/rbac.rs` | Who may call which RPC, reagent or ritual; checked live before every reagent call |
| `rbac.enforce`, `rbac.require_independent_reviewer` | `src/util.rs` `RbacConfig` | Unsigned requests refused; no self-approval of one's own runs |
| Familiars: agents with keys, allow-lists, runs isolated per familiar | `src/core/familiars.rs` | Agents as principals |
| Offline root key pinned at `config/root.pub`; root-signed `FamiliarGrant` | `src/keys.rs`, `familiar_register_grant` | A signed certificate that a core verifies against a key it does not hold |
| Petitions: held writes decided by a person | `src/core/petitions.rs` | The path by which something waits for a human |
| Audit chain, hash-linked and signed **by the core's key** | `src/core/audit.rs` | Tamper evidence against anyone without the core key |
| Signed pact threads that store each party's request bytes and signature | `pact_entries` | A precedent for storing who signed what, verifiable offline |
| TLS for `listen` and `mcp http` | `src/tls.rs` | A hosted core can be reached safely |

**What is missing:**

1. **No tree.** Operators have no parent, and familiars have no owner. Maria's three agents are not recorded as
   hers.
2. **No delegation ceiling.** A `security_admin` can bind any role to anyone. Nothing says "only what you
   hold yourself".
3. **Out of scope means refused.** Nothing sends the request to someone who could approve it.
4. **Signed by the server, not by the person.** The audit chain is signed by the core's key. Whoever holds that
   key, such as the server's host, can write "maria approved" without Maria. Operator signatures are checked,
   then discarded.
5. **Approval is not routed.** Any operator with `approve` may decide any petition. Nothing names Maria, her
   manager, or a reviewer for her team.

## Goals

- One shared core is the organization's master of record **(owner)**. It is self-hosted or centrally run, and
  reached by signed requests over TLS.
- One tree of principals. Summoners are humans, familiars are agents, and each has exactly one parent. A
  familiar's parent is a summoner. A summoner's parent is a summoner, or the organization root.
- Delegation only within one's own scope. A child's scope is always a subset of its parent's.
- What falls outside a principal's scope may be requested, and goes up the tree for a decision instead of
  being only refused **(owner)**.
- A familiar's held actions are decided by its summoner or by an admin **(owner)**. More generally, by an
  ancestor whose scope covers the decision, or by the reviewer designated for that part of the tree.
- Every link in the tree, every change of scope, and every decision is signed by the person who made it. The
  signatures are stored, and checkable with only the organization's root public key. Whoever runs the server
  cannot forge them.
- Policy belongs to the organization, not to Summonr **(owner)**. For example: who may publish rituals, whether
  teams own their own corner of the grimoire, and how strict reviewing is. Summonr provides the mechanism. It
  ships named roles only as templates.
- A tree view: summoners, their familiars, their scopes, and what is waiting for them.

## Non-goals (this design)

- Single sign-on, OIDC or SCIM provisioning. A key is the identity; an identity provider can be wired in later
  to issue charters.
- Several cores for one organization, such as regions or a laptop core that syncs. One master. Between
  organizations, pacts already apply.
- Billing or seat counting. The tree makes "active summoners" countable; pricing is not designed here.
- The desktop application's org screens. The CLI and JSON come first.
- Encryption at rest.

## Anti-goals: failures even if it works

- Any principal ending up with more than its parent, by any path: a role template, a stale charter, a
  re-parenting, or a revoked ancestor.
- The server's host, or the core's key, able to create a summoner, widen a scope, or produce an approval
  without the deciding person's key.
- An agent deciding anything: approving, escalating on its own behalf to a human who rubber-stamps, or
  managing principals.
- Escalation that floods managers until they approve without reading. Requests go to the nearest person able
  to decide, never to everyone above.
- Breaking single-owner use. A core that never enables org mode behaves exactly as today.

## Approaches considered

| | Approach | Trade-off | Verdict |
| --- | --- | --- | --- |
| A | Tree stored in the core, with signed requests | Simple; reuses operators and RBAC. The record is only as trustworthy as the core's key, so the host can forge. | Too weak alone |
| B | Delegation certificates that travel with each caller, verified per call | Survives a compromised core and works across cores. Revocation and per-call chain checks are costly, and approving is harder to explain. | Too much alone |
| C | A sign-in gateway in front of an unchanged core | Fastest to build, but two sources of truth, and the core cannot tell who approved anything | Rejected |
| **A+B** | **Signed org tree: the core stores, displays and enforces the tree (A), and every link and decision is a stored signed certificate back to an offline root (B)** | Revocation is immediate because there is one master. Certificates are verified once at arrival. Forgery needs a person's key. | **Chosen (owner)** |

## Design

### Principals and the root

- **Org mode** is switched on by `summonr org init --root-key ed25519:…`. This pins the root public key at
  `config/root.pub`, reusing the existing pin. From then on `rbac.enforce` is forced on, the local socket
  accepts only signed requests, and `listen` requires TLS **(call)**.
- The **organization root** is an offline key. It signs one thing in normal life: the charters of the first
  admins. Its private key never touches the core.
- A **summoner** is an operator with a parent. The existing `operators` table gains `parent` and
  `charter`. A **familiar** gains `owner`, its summoner. Names stay unique across both, and are never reused
  (existing rule).

### Charters: the signed links

A **charter** is a certificate signed by the parent's key. The org root signs the charters of top-level
summoners.

```
domain:   summonr-charter-v1\0
payload:  {v:1, org: <root key id>, name, kind: summoner|familiar, key: ed25519:…,
           parent: <name or "root">, parent_charter: <hash or null>,
           scope: {...}, review: {...}, issued, expires, seq}
```

- **Arrival checks.** The core verifies a charter when it arrives (`org charter add FILE`, or the
  `charter_add` RPC):
  - the signature is from the parent's current key, or from the root;
  - the parent's own charter is valid;
  - `scope` is a subset of the parent's effective scope;
  - the name and key are unused.

  It is then stored verbatim as payload bytes plus signature, in the same way as `pact_entries`.
- **Re-issuing.** Widening or narrowing a scope means issuing a new charter, with a higher `seq` for the same
  name. The newest valid charter is in force.
- **Issuing without key files.** A parent issues charters with `summonr org charter NAME …`, signed through
  their own `summonr` client. Their key never leaves their device.

### Scope

A scope has three parts, all expressed in vocabulary that already exists **(call)**:

1. **Rituals** the principal may run: names or `prefix-*` patterns (RBAC `ritual` patterns, `invoke`).
2. **Grants** the principal may hold or pass on: grant atoms in the existing form `(ritual, reagent, action,
   on, into)`, with the existing coverage rule from `src/reagent.rs`.
3. **Administrative verbs**, using the RBAC `rpc` permissions:
   - `approve` (on which rituals);
   - `charter` (issue charters for children);
   - `publish` (inscribe into the shared grimoire, optionally under a name prefix);
   - `grant` (give standing grants to rituals);
   - `audit`.

**Subset** is decided in code. Patterns contain one another as `exact ⊂ prefix-* ⊂ *`. A grant atom is
contained by another when the existing coverage rule says the parent's atom covers it. The existing role names
(`admin`, `reviewer`, `auditor`, …) become **templates** that expand into a scope when a charter is issued.
They grant nothing by themselves in org mode **(call)**.

**Effective scope** is the intersection of a principal's own scope and the scope of every ancestor, computed
live. Narrowing Maria therefore narrows her whole subtree at once, without re-signing it.

### Enforcement

- **Where checks happen.** Every check stays where checks are today: the reagent guard
  (`Run::guard_reagent_rbac`), the RPC guard, and `reagent::authorize`. In org mode they consult effective scope
  instead of role bindings. Grants on rituals still apply, as a second layer.
- **Who a run runs as.** A familiar's run executes as the familiar. Its effective scope is the familiar's
  charter intersected with its summoner's scope, and so on up the tree.

### Requests that go up the tree

**Filing.** When a principal asks for something outside its effective scope, and some ancestor's scope covers
it, the action can be filed as a **request**. This is a petition of a new kind, `authority.request`, instead of
being only refused. It applies to two kinds of action:

- an administrative act, for example Maria asking that `scribe` may also run `send-invoice`, which she does not
  hold;
- a run-time write.

**Routing.** A request goes to the **nearest** ancestor whose scope covers it, or to the reviewer designated
for that subtree.

**Who may file.** Requests are filed only by summoners. A familiar's out-of-scope action is refused, as today.
Its summoner may then file a request **(call: keeps agents from manufacturing approval load)**.

**When granted.** The decision is a signed act. If it widens a scope, the decider issues the new charter; this
is the same signature, with no second step **(call)**.

**Policy per subtree.** Each subtree is set to either `request` or `refuse`. The default is `request` for
administrative acts and `refuse` for run-time writes outside scope **(call)**. Writes inside scope that a ritual
holds keep today's petition path.

### Who decides held actions

- **Run-time petitions.** A petition from a run started by principal X may be decided by:
  - X's summoner, or X itself if X is a summoner;
  - any ancestor whose effective scope includes `approve` on that ritual;
  - the reviewer designated for X's subtree.

  This is the owner's "Maria or an admin".
- **Strict reviewing.** `require_independent_reviewer` becomes a per-subtree review setting in the charter's
  `review` field:
  - `self` (default): the summoner may decide their own familiars' petitions;
  - `other`: someone other than the summoner who started the run;
  - `two`: the summoner plus one other.
- **Designated reviewers.** A reviewer is named in the charter of the subtree root they review. That charter
  gives them `approve`. It gives them nothing else in that subtree.

### Signed acts: the record nobody can forge

- **What is kept.** Every authority-changing request and every decision is stored as the caller's signed request
  bytes plus signature, in a new append-only table `signed_acts`. Each act is referenced from the existing
  `audit_log` entry. Authority-changing requests include charters, revocations, grants, publishing and petition
  decisions.
- **What can be proven.** The core's signature on the audit chain still proves the order of events. The person's
  signature proves who decided.
- **`summonr org verify` (offline).** Given only `root.pub` and an export, it checks:
  - every charter chains to the root and is a subset of its parent;
  - every decision was signed by someone whose effective scope covered it at that time;
  - every revocation was signed by an ancestor.

  An auditor needs nothing else.
- **What a host can and cannot do.** A host with the core key can still refuse or delay service, and can
  withhold rows. Withholding is detectable through the audit chain's hash links. Forging is not possible.

### Revocation and lost keys

- **Signed revocation.** Revocation is a signed act by any ancestor, or by the principal itself. It takes effect
  immediately on the master. Everything beneath the revoked principal loses its effective scope, because the
  intersection breaks.
- **Rotating a key.** To rotate a key, the parent issues a new charter (`seq + 1`) with the new key. Descendants'
  charters name their parent by name and `parent_charter` hash, so they stay valid after an ordinary rotation.
- **A compromised key.** When a key is marked **compromised**, the charters it issued after a stated time are
  void. The nearest ancestor re-issues those it still wants, with `summonr org recharter SUBTREE` **(call)**.

### What people see

```
$ summonr org tree
acme  (root ed25519:9f2c…, offline)
├─ kash         summoner · template admin
│  ├─ codex     familiar · runs repo-status
│  └─ gemini    familiar · runs repo-status
└─ maria        summoner · runs inbox-triage · grants mail/Inbox · review: self
   ├─ scribe    familiar · runs inbox-triage          held writes → maria, kash
   ├─ dana      summoner · runs inbox-triage          requests → maria
   └─ (2 requests waiting for maria)
```

- `summonr org tree --json` gives the same, for tools.
- `summonr org show NAME` shows the effective scope, with each limit traced to the ancestor that imposes it.
- `summonr org requests` lists what waits for the caller.

### Commands

Every new clause gets a keyword and a flag spelling, with a paired test in `src/grammar.rs` (AGENTS.md).

| Command | Purpose |
| --- | --- |
| `org init` | Turn on org mode and pin the root key |
| `org charter` / `org charter add` | Issue a charter / submit one |
| `org revoke` | Revoke a principal |
| `org recharter` | Re-issue a subtree after a compromised key |
| `org tree` / `org show` | Display the tree / one principal |
| `org requests` / `org request` | List requests waiting for you / file one |
| `org review` | Set a subtree's review setting and reviewer |
| `org verify` | Offline check of the whole record |
| `org export` | Export the record for an auditor |

`familiar new` in org mode issues a charter from the caller to the new familiar. The familiar's parent is the
caller.

### Migration

- **Without org mode,** nothing changes.
- **`org init` on an existing core** refuses while operators or familiars lack charters. It prints the commands
  that would issue those charters:
  - top-level summoners from the root;
  - familiars from the summoner the owner names.

  No principal is ever attached to a parent by guessing **(call; AGENTS.md "nothing inferred")**.

## Left to the builder

- Table layout, indexes, and caching of verified charters.
- The exact canonical JSON for charters and acts; follow `FamiliarGrant` and the pact entries.
- The algorithm for comparing scopes, as long as it is exact and refuses what it cannot decide.
- The text of errors and of the tree view.
- Which existing RPCs fall under which administrative verb. Produce the mapping table as part of the plan, for
  owner review.

## Settled after the builder check (calls)

- **Code facts the plan must account for.** Operator and familiar keys are generated on the core host today
  (`operator_new`, `familiar_new`). The operator RPC guard is a hard-coded per-role list
  (`OperatorRole::allows`). RBAC `rpc` and `ritual` permissions are stored but enforced nowhere. Ritual and
  administrative-verb checks in org mode are therefore **new enforcement**, not swaps.
- **Administrative verbs.** The five verbs are named templates, not a closed list. A scope may carry any RBAC
  `rpc` permission. The plan delivers the RPC-to-permission mapping table for owner review. In org mode, what
  only the unsigned owner can do today becomes ordinary permissions:
  - proposal decisions and `user_only` inputs;
  - choice of model and settings;
  - fences, peers, pacts, witnesses, and `audit_prune`.
- **What an approval signs.** A decision signs a digest of the held action's stored content (operation,
  arguments, selection), not just its id. The client fetches, shows and hashes each petition. `all` is expanded
  on the client into a list of digests. A digest mismatch is refused.
- **Routing.** Each request goes to exactly one place:
  - to the designated reviewer, if the subtree has one;
  - otherwise to the nearest ancestor whose effective scope covers the request.

  A reviewer's power comes from the charter that names them. It covers that subtree's scope only. They need no
  grants of their own. Reviewers may sit anywhere in the tree. Under `self`, a summoner may decide petitions
  from their own runs and their familiars' runs.
- **Moving someone (re-parenting).** It is supported. A charter with `seq + 1` names the new parent, and it must
  be signed by a principal whose effective scope covers both the old and the new position. The principal keeps
  their name and history. Their children's charters stay valid. Pending requests are routed again.
- **Narrowing and widening.** Narrowing never voids descendants. Their effective scope shrinks because it is an
  intersection. If the ancestor is widened again, descendants regain at most what their own charters say. To
  remove rights permanently, revoke or re-charter. `org verify` checks each charter against the parent charter
  it names (`parent_charter`): the one in force at issue time.
- **Clocks and compromised keys.** Signer timestamps are not trusted for cutoffs. A key marked compromised voids
  **everything it signed**. The nearest ancestor re-charters what it still wants (`org recharter`). Witnessing
  of the audit head is recommended for org mode, using the existing `witness` and TSA features, but not
  required. "Withholding is detectable" holds only when an outside party keeps the chain head.
- **Runs from outside the tree.** Every pact is owned by the summoner who agreed it, and pact management is a
  permission. Inbound pact calls run under the pact's bounds, as today, intersected with the owning summoner's
  effective scope. Their held actions are routed like that summoner's own.

## Keys and deployment (owner, 2026-12-04)

**The fixed rule (owner).** A summoner's key is created on that person's own device, or on a hardware token, and
never by the core. In org mode, the core refuses `operator new`. It accepts summoners only through a charter
that carries a public key. This is what makes a person's signature unforgeable by the host.

**Everything else is the organization's choice (owner).** The design supports these setups side by side:

| Setup | Summoners | Familiars | Models |
| --- | --- | --- | --- |
| Local agents | Key on laptop; remote client to the master | Run on the summoner's laptop; key there | Local or central |
| Central GPU farm | Key on laptop or token | **Hosted**: run beside the master or on farm workers; key held there | Central |
| Distributed company | Each person's own setup; remote client over TLS to a remotely hosted master | Either | Either |

**Key custody.** Each charter records where the key is held: `custody: device | token | hosted`. Hosted custody is
allowed for familiars only.

- **Organization policy** sets the least custody it accepts, per subtree. For example:
  - admins require `token`;
  - summoners require `device` or better;
  - familiars may be `hosted`.

  The core refuses a charter below the subtree's minimum.
- **What custody proves.** Custody is declared by the signer, not proven by the core. It records what the parent
  vouched for **(call: hardware attestation is a later step)**.
- **What a hosted familiar risks.** Whoever hosts its key can act as that familiar, so it is still bounded by its
  charter. It can never approve, charter, or request, because those are summoner actions. The tree view and
  every record show `hosted` beside it.

**Remote client (in scope).** Every human command works against a remote master with no local core:

- the client holds the summoner's key, or reaches its signer;
- it signs requests in the existing envelope, using the operator purpose instead of the familiar purpose;
- it pins the master's key and URL, compared by fingerprint, as `peer add` does today;
- it talks over TLS.

Familiars on a laptop reach the master the same way, as `mcp --name X --via master` does today.

**Signers.** Signing goes through one interface with two implementations **(call)**:

- a key file, mode 0600, as today;
- an external signer command, in the manner of git's `gpg.program`.

The external signer is how hardware tokens and OS key stores plug in. It is built in the first version.
Integration with a specific token, such as a YubiKey over OpenPGP Ed25519 or PIV, is a later step.

**The host and `config.yaml` (call; the owner did not choose).** For the first version the host stays trusted for
its settings: providers, reagent connections, and commands. Every load is already in the signed audit chain with
the file's hash, so a change can be made but not hidden. Settings signed by an admin, with unsigned settings
refused, are a later step.

## Decisions after review (owner, 2026-12-04)

- **The documentation is corrected first.** `book/src/governance/access-control.md` currently implies two things
  that are not true:
  - that RBAC `rpc` and `ritual` permissions are enforced (they are stored, not checked);
  - that custom roles restrict RPCs (the operator RPC guard is a hard-coded list per role).

  The page is corrected to match the code before any of this design is built.
- **Org mode replaces role bindings.** In org mode an operator's `role` column and `rbac_actor_roles` bindings
  grant nothing. Roles survive only as templates that expand into a charter's scope. There is one model of
  authority per core, never two.
- **No availability promise.** One master is one point of failure. High availability, replication and backup
  are non-goals, stated so.
- **Scope of the first build: phase 1 only,** piloted on the owner's own setup. The owner is the admin
  summoner. `claude`, `codex` and `gemini` are familiars under the owner, with their current allow-lists as
  their charter scopes. Phases 2–5 wait for what the pilot shows.
- **The CLI signs requests.** The core already accepts operator-signed envelopes (`handle_signed`, `operator_by_key`),
  but no CLI command sends one. In org mode the local socket refuses unsigned requests, so phase 1 includes the
  CLI signing as a summoner over the local socket with a local key file. The remote client (phase 2) extends
  the same path over TLS.

## Phasing (call)

1. **Tree and scopes on one core:**
   - charters, effective scope, the new ritual and RPC enforcement;
   - `org tree`, `org show` and `org init` with migration;
   - local signers only.
2. **Remote client:** operator envelopes over TLS, pinning, and the external signer interface.
3. **Requests and review:** routing, review settings, approvals that sign digests, and `org requests`.
4. **Offline verification:** `signed_acts`, `org verify`, `org export`, revocation and `recharter`.
5. **Later:** token attestation, signed settings, desktop screens, identity-provider-issued charters.
