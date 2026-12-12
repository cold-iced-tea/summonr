# Summonr: Out-of-Process Capability Confinement, Non-Classical Control Flow, and Cryptographic Provenance for Hybrid Deterministic–Probabilistic Execution

**Implementation examined** · Local working tree on `master`, based on `30aded7c773f53b60e26990a75ab208ed415478d`. The hardening changes described below are uncommitted. Paths are relative to the working tree. Section 8.2 is a separate proposal.

## Abstract

A model may nominate an action, a resource and a justification in one completion. A service that treats those three strings as sufficient permission gives the source of the completion effective control over the resource. Summonr separates the decisions. A client asks a core to instantiate a saved program. The core checks the caller, definition, operation, scope, budget and approval requirements at different points in execution. A held effect becomes a durable request for a subsequent decision. Signed records allow a verifier to compare retained observations with prior commitments.

The resulting guarantees have three independent premises. The operating system must withhold alternative authority from the caller. Each adapter must accurately describe and enforce its effects. A verifier who needs freshness must remember something outside the state being verified. No signature proves that an inference was correct, that a shell was isolated or that a remote effect and a local commit happened atomically.

## Implemented in the working tree

### 1. Cybernetic problem statement and threat model

#### 1.1 Channel collapse

Let $P$ denote a trusted procedure, $D$ an untrusted observation, $M$ a model and $A$ the set of effects available to a host. A prompt assembler $e$ and decoder $g$ induce a stochastic policy

$$
q(a\mid P,D)=\Pr[g(M(e(P,D)))=a].
$$

Even when $e$ is injective and marks message roles, the model can condition its output on both inputs. If the host executes any syntactically valid $a\in A$, an adversary controlling $D$ can search for observations that increase the mass on an undesired action. Channel collapse here means that both instruction and observation influence the same downstream authorization decision. It does not require an ambiguous serialization or a malicious model. A field constrained to two valid account identifiers can still select the wrong account.

For principal $p$, definition hash $h$ and world state $s$, let $C(p,h,s)$ be the effects admitted by policy. The design objective for mediated effects is

$$
\forall D,\quad \mathrm{Applied}(p,h,D,s)\subseteq C(p,h,s).
$$

This is a safety specification, conditional on correct mediation and the actual state at the adapter boundary. It says nothing about selecting the best member of $C$, availability, confidentiality within $C$, or actions available outside the service. The executable checks span `crates/summonr-core/src/core/principal/authorize.rs`, `crates/summonr-core/src/exec.rs` and `crates/summonr-reagents/src/reagent.rs`.

#### 1.2 Requisite variety, with the conditioning made explicit

Let $D$ be a disturbance, $R$ the regulator's response and $Y$ the consequential outcome. Use finite alphabets and bits. Suppose the plant can erase at most $C$ bits of disturbance ambiguity after the response and outcome are known, so $H(D\mid Y,R)\le C$. The chain rule gives

$$
H(Y)\ge H(Y\mid R)
=H(D\mid R)-H(D\mid Y,R)+H(Y\mid D,R)
\ge H(D)-I(D;R)-C.
$$

Equivalently the lower bound is $H(D)-H(R)+H(R\mid D)-C$. Dropping the nonnegative conditional term yields the weaker $H(D)-H(R)-C$. This is the information-theoretic reading of [Ashby's requisite variety, chapter 11](https://ashby.info/Ashby-Introduction-to-Cybernetics.pdf#page=111). The assumption on $C$ matters. A plant that maps every disturbance to a harmless constant can absorb the entire disturbance variety.

The expression $H(Y)\ge H(D)-H(R\mid D)-C$ **does not hold in general**. Take a fair bit $D$, $R=D$, $Y=D\oplus R$ and $C=0$. Knowing $Y,R$ recovers $D$, yet the expression demands $0\ge1$. A deterministic regulator can be maximally informative. Independent sampling noise raises $H(R\mid D)$ without improving its knowledge of the disturbance.

The engineering implication is to give the regulator useful distinctions before commitment. Typed paths, enumerated actions, measured costs and resource digests let a finite controller distinguish states that require different decisions. Denial and deferral reduce the reachable outcome set. The entropy bound supplies no numerical security guarantee for a particular ritual.

#### 1.3 Why post-effect correction is insufficient

Suppose an actuator emits a message at time $t$ and an error sensor reports a policy violation at $t+\delta$. The event “recipient has observed the message” is monotone in history. No compensating transition can remove it. Even for reversible storage, readers can observe an intermediate version. A safety property over prefixes requires a guard before the first externally visible transition. Postconditions remain useful for diagnosis. An `unverified` outcome can follow an effect that actually took place (`crates/summonr-proto/src/outcome.rs`, `crates/summonr-core/src/core/petitions.rs`).

In [Hardy's confused deputy](https://www.cis.upenn.edu/~sga001/classes/cis331f19/resources/hardy88confused.pdf), the requester supplies a designation while the deputy supplies its own authority. Here the attacker can control a document, a model reply, a tool result or the entire agent session. Assume arbitrary requests on the channels available to that principal, retries, concurrent world changes and attempts to mix authority across calls. The protected objects include file contents, outbound actions, model spend, approval records and private evidence.

The trusted computing base includes the kernel and account configuration, core process, key custody, configuration and installation paths, relevant backend and reagent implementations, and the actual programs behind configured operations. A compromised owner, root, a malicious authorized program or a provider that retains submitted context lies beyond the local grant theorem. Separate the authority to start a run, to spend a resource, to observe its record and to approve a pending effect. None follows logically from the others.

### 2. Out-of-process reference monitor and dual-socket topology

```text
 Owner account / protected runtime             Separate Linux agent account
 +-------------------------------+             +--------------------------+
 | owner CLI    signed clients   |             | shell, agent, MCP client |
 | trusted stdio MCP bridge (*)  |             | restricted CLI or bridge |
 +----------------+--------------+             +-------------+------------+
                  |                                          |
      core.sock 0600, private dir                agent.sock 0660, group dir 0750
                  |                                          |
      unsigned UID gate OR signed                SO_PEERCRED -> configured UID
      envelope and principal lookup              -> familiar, no signed frames
                  |                                          |
                  +--------------------+---------------------+
                                       v
                     principal + method + object checks
                     saved ritual, grants, floors, meters
                          /             |              \
                  model backend    reagent adapter    petition queue
                                        |               | owner decision
                                        +<--------------+ reauthorize, recheck
                                        v
                                 external resource
                         events / SQLite / signed records

 (*) A trusted bridge may hold credentials unavailable to its stdio client.
     MCP is a client protocol. It does not create a third privilege level.
```

#### 2.1 Transport and identity

`crates/summonr-proto/src/ipc_frame.rs` writes a four-byte unsigned big-endian byte count followed by the `serde_json::to_vec` body and flushes. Both directions reject lengths above $64\cdot 2^{20}$ bytes. EOF before the first header byte ends the stream cleanly. A partial header or short body fails the exact read. `crates/summonr-core/src/rpc.rs` and `crates/summonr-core/src/core/server.rs` use JSON-RPC 2.0 framing. The ordinary request carries `id`, `method` and `params`. An authorized `subscribe` can take over the stream and send `event` notifications. MCP stdio in `src/mcp.rs` uses line-oriented JSON-RPC. Idle socket subscriptions poll for disconnects and release their registrations on exit. The stdio reader shares the 64 MiB payload ceiling. It allows two extra framing bytes for CRLF. On oversized input it attempts a JSON-RPC parse-error reply, joins outstanding workers and returns exit 2 without dispatching any suffix of the frame.

The owner listener binds `core.sock` and requests mode `0600`. Protect its enclosing runtime directory as `0700`. On Linux the unsigned path compares peer credentials with the core's effective UID. A non-owner has a `ping` exception. Missing, null or empty `caller` on the eligible unsigned path selects `Owner`. The literal `agent` selects `Agent`. Other claims are refused. When `core.owner_channel` selects `OwnerChannel::Key` or active organization policy requires signed requests, the unsigned exceptions include `ping`, `identity`, `chain_verify` and `audit_verify`, with restricted bootstrap for `owner_key_init`. The code distinguishes socket accessibility from permission to dispatch a method (`crates/summonr-core/src/core/server.rs`, `crates/summonr-core/src/core/principal/mod.rs`).

The signed branch carries a `signed` object with `v`, `payload`, `key` and `sig`. Version 1 verifies the signature on the transmitted payload bytes before interpreting them. The request payload contains `purpose`, `familiar`, `audience`, `ts`, `nonce`, `method` and `params`. Here `familiar` carries a public-key identifier. The request purpose is `summonr/request/v1`, the reply purpose `summonr/response/v1`. The timestamp window is 120,000 ms and `new_nonce` draws 16 random bytes rendered as hex. Replies bind `in_reply_to`. The payload and signature use standard Base64. Signing domains are `summonr-signed-request-v1\0` and `summonr-signed-response-v1\0` in `crates/summonr-authority/src/keys.rs`. The request ID alone provides no authentication. See `crates/summonr-core/src/envelope.rs` and `crates/summonr-core/src/core/signed.rs` for the envelope and replay checks.

For the optional Linux listener, `agents.group`, `agents.dir` and `agents.users` identify the group, traversable directory and account mapping. Group permissions admit connections. Kernel `SO_PEERCRED` supplies the UID. The server rejects an unmapped UID and signed frames, implements `agent_whoami`, authorizes the method for the mapped familiar, removes client `caller` claims from object parameters and dispatches as `familiar:NAME`. An agent-socket RPC error uses JSON-RPC error code `-32000` with application `code`, `exit` and `detail` nested under `data`. A spoofed field on an otherwise allowed request can be discarded without rejecting that request. This is tested directly in `crates/summonr-core/src/core/agent_socket.rs`. The owner UID cannot be configured as an agent user.

#### 2.2 Principal unification and deployment

`PrincipalId` has `Owner`, `Agent`, `Operator(String)`, `Familiar(String)` and `Pact(String)` variants. “Magus” denotes the human owner in this discussion. The Rust variant is `Owner`. `PrincipalGuard` installs a thread-local principal and restores the previous binding on drop. `require_principal` refuses missing context. Attribution through `ActorGuard` is separate from authorization. Effective-principal resolution combines stored identities and scopes with live policy. The core checks both coarse RPC access and actions such as running a particular ritual. See `crates/summonr-authority/src/principal.rs`, `crates/summonr-authority/src/scope.rs`, `crates/summonr-core/src/core/principal/store.rs`, `crates/summonr-core/src/core/principal/authorize.rs` and `crates/summonr-core/src/core/audit.rs`.

For the stored principal hierarchy, `resolve_effective_principal` walks toward `owner` for at most 64 iterations. It starts with unrestricted scope and local scope, meets each with the current row and retains the earliest expiry. It rejects cycles, missing links, revocations and expiries at or before the evaluation time. Active organization policy also requires a charter on operator and familiar rows. For a path of rows $p_0,\ldots,p_k$, the result is $(\bigwedge_i S_i,\bigwedge_i L_i,\min_i e_i)$ with absent expiry modeled as infinity. The two meets concern different policy domains. At the core boundary `Core::authorize` handles visibility separately and refuses a file-path run target to non-owners before dispatching the principal-specific decision (`crates/summonr-core/src/core/principal/authorize.rs`). No child can restore an action removed by an ancestor. The resolver lives in `crates/summonr-authority/src/principal.rs` and the database lookup in `crates/summonr-core/src/core/principal/store.rs`.

A named MCP familiar can submit a draft through `propose_ritual`. Proposal acceptance, grant issuance and petition permission remain separate owner-side decisions. The projection in `src/mcp.rs` reduces available tools. A shell-capable peer must also be unable to reach owner credentials, the owner's socket, writable trusted configuration, the database and equivalent direct actuators. The no-shell alternative depends on a genuinely isolated client with only the trusted bridge. See `book/src/start/agent-isolation.md` and `src/cli/possess.rs`.

#### 2.3 Anderson's reference-monitor criteria

The [reference-monitor criteria](https://csrc.nist.gov/glossary/term/reference_monitor) are evaluation obligations.

| Obligation | Mechanism | Residual proof obligation |
|---|---|---|
| Complete mediation | The core resolves identity and action. The executor consults the adapter and repeats checks on permission. | Enumerate every route to the resource, including child calls, background work and direct OS access. |
| Tamper resistance | Separate process, protected sockets, independent credentials and signed records. | Prevent modification of service state, binaries, commands and policy by the constrained principal. |
| Verifiability | Typed policy, deterministic evaluation, explicit adapters and reproducible traces. | Review the entire reachable trusted code and its dependencies. The repository provides tests, not a machine-checked noninterference proof. |

A conventional SDK linked into an adversarial process cannot enforce these obligations by itself. The caller can omit a library call, mutate its state or use an ambient descriptor. Memory isolation or a kernel-enforced capability system could change this premise. A daemon under the same unrestricted UID also leaves an ambient path. The operative distinction is which principal controls the final actuator.

### 3. Ritual IR, static analysis and evidence

#### 3.1 Three representations

A source file, a resolved definition and an executable plan have different identity conditions. Conflating them leads to incorrect claims about both hashes and static checks.

1. **Decode.** `parse_file` uses a duplicate-key pass and typed YAML deserialization. `parse_definition` has a strict JSON route. Authoring produces `Ritual` with declarative `Step` records. Typed inputs undergo coercion and schema checks. `resolve_inputs` rejects undeclared or missing required inputs. The narrower `resolve_authority_inputs` resolves the inputs needed for requirements. `user_only_changes` identifies attempts to change owner-only values from their defaults. See `crates/summonr-ritual/src/ritual/parse.rs`, `crates/summonr-ritual/src/ritual/mod.rs`, `crates/summonr-ritual/src/ritual/inputs.rs` and `crates/summonr-proto/src/schema.rs`.
2. **Resolve.** `prepare_with_reader` fills missing binding content from documents, hashes the content bytes, then pins child references in `steps` and `finally` through a resolver. The core supplies the filesystem and saved-definition context in `crates/summonr-core/src/ritual.rs`. An unresolved child or a missing document can stop preparation before a run exists.
3. **Check.** The validator propagates `Ty`, references and value provenance against the operation catalog, checks branch and loop scopes, arguments, target positions, hold conditions and return compatibility. `validate_with_catalog` returns a `ValidationReport` with `effects`, `warnings` and `return_types`. Effects include called rituals. The absence of validation errors therefore does not imply an absence of warnings. The catalog abstraction matters because configured commands and remote tools affect available signatures. The offline command `summonr compile FILE --json` checks the available contract. It cannot promise future grant coverage or a matching resource version. See `crates/summonr-ritual/src/ritual/types.rs`, `crates/summonr-ritual/src/ritual/validate.rs`, `crates/summonr-proto/src/tool.rs` and the core entry points in `crates/summonr-core/src/core/resolve.rs` and `crates/summonr-core/src/core/inscribe.rs`.
4. **Persist and execute.** Inscription stores a versioned definition. The executable `Step` in `crates/summonr-backend/src/plan.rs` has variants `Operation`, `Model`, `Ritual`, `Each`, `If` and `Match`. A branch carries executable children. An operation carries arguments, verification, hold and binding options, retry and fallback. `crates/summonr-core/src/exec.rs` executes this representation with live scope and meters. A successfully typed operation can still be denied, exhausted, stale or unverified.

#### 3.2 Content identity and the “true name”

For prepared definition $r$, let $J_r$ be the string produced by `canonical_value(r, false).to_string()`. Its value is obtained through `serde_json::to_value` of the typed definition. The implementation relies on ordered object keys. Then

$$
h_r=\operatorname{hex}(\mathrm{SHA256}(\mathrm{UTF8}(J_r))).
$$

`canonical_json` and `content_hash` are in `crates/summonr-ritual/src/ritual/parse.rs`. Legacy stored definitions have a compatibility route for `essence` versus `mana`. The name is a commitment to this serialization, including resolved content, with no claim of semantic equivalence or cross-language canonicalization under an external standard.

A one-byte change to the **canonical bytes** changes the hash except in the event of a collision. An edit to a YAML comment need not change anything. Identical latest content can reuse the existing version. Replacement with changed content creates a new binding problem. `pending_bindings` groups prior grant scopes by reagent, action, `on` and `into`, excluding scopes already bound to the new hash. The user reviews suspended scopes with `summonr allow NAME --confirm`. Old versions retain their own bindings. Restoring a previously authorized hash is materially different from introducing a novel hash (`crates/summonr-core/src/core/inscribe.rs`, `crates/summonr-core/src/core/grants.rs`).

This “true name” does not freeze the implementation of a configured command, provider weights, the kernels of remote services or live filesystem contents. Those dependencies require separate controls.

#### 3.3 Provenance of target selection

Consider a model selecting both the content of a report and its pathname. The content may legitimately be free-form. The pathname designates authority. The validator asks the operation catalog for write-target values, including configured `ToolTargets::Named` positions. A misspelled configured target must not silently remove a guard. The following abstraction summarizes `SourceKind` in `crates/summonr-ritual/src/ritual/validate.rs`.

| Origin | Ordinary write target | Model-dependent hold expression |
|---|---|---|
| `Raw` | Refused | Refused |
| `Segment` | One `data.name_segment` component in an eligible literal path template | Refused |
| `Endorsed` | A bounded choice, e.g. enum or `data.choose` over literal alternatives | Refused |

Dependency can travel through computed values, control flow, loop variables and child arguments. An endorsement bounds the set of choices. It does not prove the chosen value correct. A trusted input can still be hostile in the ordinary sense. The target check is specifically about classified model influence.

`hold: true` does not waive this check. A ritual can explicitly declare `open_target: true` or `unwarded_target: true` on a write. Live execution also checks whether covering authority permits open targets. That second check is essential when the author and grant issuer are different principals. A dynamic `hold` must be a compatible boolean reference without model provenance. Otherwise the model could influence whether its own action receives review.

#### 3.4 What counts as pure

`op_is_pure` consults `tool_meta` and requires effect `pure`. `Run::steps_pure` recursively checks each operation including fallback, excludes operations with verification, rejects model steps, checks all relevant branches and nested loop bodies, and resolves child versions, hashes, depth and both executable step lists. Unavailable child definitions or failed compilation do not establish purity. See `crates/summonr-core/src/exec.rs`, `crates/summonr-backend/src/plan.rs` and `crates/summonr-ritual/src/stdlib.rs`.

A pure `data` computation can execute with zero inference requests and zero tool-call charges. A read can be deterministic and still consume tool authority and budget. A child model call spends against ancestor limits. A pure loop body bypasses the ordinary iteration debit. The core still checks liveness, sizes and applicable iteration bounds. Section 4.2 gives the exact distinction. Replay uses the same executor.

#### 3.5 Evidence capture is a dynamic operation

There are two different relations. The compiler tracks dependencies and can reject a model-controlled write target. The executor collects file observations for later approval. The source contains **no general compile-time read-set/write-set disjointness proof** and no general rule rejecting a ritual merely because it writes a file it read.

The run tree shares a ledger in `crates/summonr-core/src/exec/premises.rs`. The executor records step references from templates, compiled guards, match selectors, evaluated switch cases and the chosen arm, each sources and child arguments. Nested execution inherits control dependencies. Results of nested work contribute to the enclosing call or loop. Repeated step names union their edges. A pending action selects transitive upstream observations. Literal actions without references, unresolved dependencies and mandatory unknown or partial-failure holds conservatively retain the wider history. This can still include unrelated reads. The compile and rehearsal lint names possible file self-invalidation sites with matching root and path expressions.

For file text, JSON, stat and image operations, evidence comes from the returned bytes or the digest of the adapter's actual input stream. A parsed JSON object alone cannot reconstruct whitespace. Evidence uses the lexical path, first digest, ordered observations with step IDs, successful local mutation records and the expected digest for the selected dependencies. An observed change unexplained by an intervening matching write sets a sticky drift flag. Conflicting relevant versions, unpinned or drifted histories fail stale. The 256 MiB evidence ceiling includes regular files larger than 16 MiB. Permission reopens the path without following symlinks, checks regularity and streams SHA-256 in 64 KiB chunks with a one-byte overflow probe. The ceiling governs pin eligibility and rechecking. The original stat adapter may hash more for its own result. Directory, missing and otherwise unhashable returned local observations carry explicit unpinned markers. A failed operation need not produce a result. There is no universal network-response pin.

The pending row and encoded evidence share one SQLite INSERT. Existing null and path-to-hex legacy records remain readable. Malformed stored evidence is an error. Changes between observation, publication, permission and the external effect remain possible.

### 4. Grants, attenuation, budgets and prescripts

#### 4.1 Two levels of authorization

A principal's right to run a named procedure does not supply the procedure with an operation grant. `Scope`, `LocalScope` and `GrantPattern` implement containment and intersection for delegated policy. `Grant` describes a concrete operation atom. Resolve the former at the principal boundary and the latter at the reagent boundary (`crates/summonr-authority/src/scope.rs`, `crates/summonr-authority/src/principal.rs`, `crates/summonr-core/src/core/principal/authorize.rs`).

Write a grant as $g=(r,a,O,I,f,u)$ for reagent, action, source constraints, destination constraints, hold floor and permission for open targets. For a needed atom $n$, `Grant::covers` requires equal reagent and action and satisfaction of every constraint named by $g$ in the corresponding map of $n$. For ordinary map keys,

$$
M(G,N)=\bigwedge_{k\in\operatorname{dom}G}
(k\in\operatorname{dom}N\ \land\ G[k]=N[k]).
$$

An absent covering grant denies a protected request. An **existing** atom with empty scope maps is broad. Extra keys in the need do not by themselves defeat coverage. Consequently “closed world” must be applied at the right layer. Declared ritual inputs, operation argument validation and configured command parameters constrain admissible arguments. Grant matching alone does not require equality of the two key sets. See `crates/summonr-reagents/src/reagents/cmd_reagent.rs` for parameter validation and `crates/summonr-reagents/src/reagent.rs` for adapter authorization.

For directory-rooted reagents, `on.under` covers the directory or a proper descendant under path-component comparison. `root` uses normalized equality. Path constraints in `into` require normalized equality. The lexical operation is separate from descriptor-relative filesystem checks. `meet_scope_maps` combines compatible constraints, takes the deeper of nested subtrees and rejects disjoint constraints. `intersect_grants` pairs matching reagent/action atoms, intersects both maps, takes the maximum floor and logical AND of `open_targets`. `narrow_grants` uses requirement atoms to restrict available authority. These operations are defined in `crates/summonr-ritual/src/ritual/mod.rs`.

For a fixed scope, `Never < Model < Always`. `Store::grants` starts from rows with `ritual_hash == Some(requested_hash)` and folds stricter floors and open-target restrictions for the same scope across all recorded hashes. A legacy null hash does not satisfy that initial equality. At the adapter boundary `FloorSeen::record` takes the strictest floor over covering grants and conjoins open-target permission (`crates/summonr-reagents/src/reagent.rs`). A broad grant is therefore insufficient to bypass a stricter covering grant. Pinning and conservative policy inheritance are separate controls (`crates/summonr-core/src/store.rs`). A child may spend only within its inherited and authorized authority. It cannot amplify a parent's permissions by naming a more privileged saved procedure.

#### 4.2 Mana, admission and finite pure execution

`Mana` has optional `tool_calls`, `items`, `requests`, `tokens`, `time`, `cost` and `cleanup_time` fields (`crates/summonr-ritual/src/ritual/mod.rs`). For dimension $d$, the limiting headroom along an active call chain is

$$
B_d=\min_{m\text{ with a cap on }d}\max(0,L_{m,d}-U_{m,d}).
$$

An omitted cap and an explicit zero differ. The executor charges shared ancestor meters. Counted calls can be denied before dispatch. Actual provider token usage and costs may only become known afterward. Post-call usage checks can stop further work but cannot recover an already incurred provider charge. The accounting uses integer micro-US dollars for monetary amounts. Cleanup has its own time allowance, by default 30 seconds with a ten-minute maximum. See `crates/summonr-core/src/exec.rs` and `crates/summonr-proto/src/config.rs`.

**Zero-mana work remains bounded during both execution and replay.** The controls have different units and activation conditions.

| Control | Exact scope |
|---|---|
| Wall time | `mana.time` supplies an explicit ceiling. Otherwise `limits.run_time` defaults to 600,000 ms. `check_live` checks storage health, applicable job claim, cancellation and meter usage. These checks are cooperative. |
| Loop items | `admit_loop_item` calls `admit_item` for an impure body. A proven pure body spends no `mana.items`, even if it iterates over a long list. |
| Schema-constrained lists | Where declared, `minItems` and `maxItems` bound array length at validation in `crates/summonr-proto/src/schema.rs`. These constraints apply independently of the iteration debit. |
| Quantified predicates | `MAX_QUANT_ITERS` is 10,000 shared iterations per expression evaluation, including nested quantifiers. Exhaustion is an evaluation error. |
| Data sizes | `limits.data_bytes` defaults to 1,048,576 bytes and is clamped to 65,536–16,777,216. Expression construction and bounded library results enforce size checks. |
| Collected pure-loop results | With no explicit enclosing deadline, including the default-only case, serialized item records charge enclosing bounded pure loops. An explicit enclosing time budget disables this additional aggregate bound. Individual operation limits remain. |

See `crates/summonr-core/src/core/pure_mana_tests.rs`, `crates/summonr-ritual/src/ritual/expr.rs`, `crates/summonr-ritual/src/stdlib.rs` and `crates/summonr-backend/src/io.rs`. A data-size bound constrains particular values and records. It is neither a process RSS limit nor a universal cardinality limit on all pure loops. Replay can exhaust a current deadline even if recording succeeded.

#### 4.3 Shared pools as reservations

`draw_pools_caps` in `crates/summonr-core/src/core/pools.rs` considers matching pools of the applicable kind. The selector in `crates/summonr-proto/src/config.rs` accepts a matching ritual **or** a matching familiar, with two empty lists covering all. Ordinary production and exploration budgets have distinct admission policies. A matching production pool blocks an experimental sweep. Killed or expired pools block new draws. A child charges through the root. Selection and admission are documented in `book/src/schools/abjuration/pools.md` and implemented alongside `crates/summonr-core/src/core/experiments.rs`.

For each configured pool dimension $d$ among cost, tokens, requests and time, let $S_{p,d}$ be counted usage from settled draws and $Q_{p,d}$ be outstanding reservations. The new root ceiling is the minimum of its own applicable cap and all matching residuals

$$
L'_d=\min\left(L_d,\min_{p\text{ bounding }d}[B_{p,d}-S_{p,d}-Q_{p,d}]_+\right).
$$

The core computes the joint cap before recording each pool's reservation. A dimension absent from a particular pool reserves zero in that pool. If a run allows 12 requests and two pools have 8 and 5 available, the effective cap is 5 and both pools reserve 5. There is no right to spend 13 requests. `pool_draws` has one row per `(summon,pool)`. An active reservation stays counted across window boundaries. Settled usage is selected using end time, with epitaph and draw-time fallbacks. The aggregation has conservative fallbacks where actual expenditure is missing. Zero recorded model requests can distinguish zero inference cost from unknown cost. Consult `pool_usage_in` for the per-dimension SQL.

This is a lease in the accounting sense. There is no independent transferable bearer token or timer that simply frees a still-running reservation. `finalize_draw_tx` records the epitaph hash and shadow cost in the run-ending transaction. The usage query joins run and receipt state. Pool configuration rejects token and request limits, cost in microdollars, time and windows in milliseconds exceeding the signed SQLite integer range. Informational shadow-cost totals saturate at the signed maximum when stored. Reported shadow costs measure configured friction and are distinct from the provider's invoice. Durable accounting cannot atomically commit a provider's billing system.

#### 4.4 Prescripts and the permit transition

[Saltzer and Schroeder](https://web.mit.edu/Saltzer/www/publications/protection/) discuss prescripts as constraints on changes to access control. Summonr's analogy is a precondition on an effect. One decision establishes a policy and a second decision can release a concrete action. It is not a general implementation of their access-control-list mechanism.

For an authorized live write, summarize the effective hold decision by

$$
H=H_{\rm floor}\lor H_{\rm unknown}\lor H_{\rm partial}
\lor H_{\rm step}\lor H_{\rm pact}.
$$

The executor records applicable causes in `held_by` in order as `floor`, `unknown`, `partial_failure`, `step` and `pact_caller`. The floor holds for `Always`, for `Model` with model-dependent provenance, or when a successful probe observed no covering grant. An actual live authorization denial is not converted into a grant by asking the owner to permit a write. Simulated I/O has a separate refusal path. `Never` cannot suppress a mandatory unknown or partial-failure hold (`crates/summonr-core/src/exec.rs`).

The core records rendered arguments, operation, verification request, selection context, reason and applicable bindings. An explicit hold on an operation without known target binding requires `unbound: true` unless the hold is literally false. At execution, a floor-, abstention- or partial-failure-forced hold can produce an unbound petition without that author opt-in. When `requires_unbound` is set, ordinary permission is refused until the owner supplies `--unbound`. A missing target and a missing binding differ. For a bindable file write, the digest is the literal `missing` when absent or `sha256:` followed by lowercase hex for an existing regular file. Nonregular targets are refused. See `crates/summonr-reagents/src/reagents/file_reagent.rs`. Configured commands define a different resource observation (`crates/summonr-reagents/src/reagents/cmd_reagent.rs`).

The global `petition_ttl` supplies the ceiling for a step-specific TTL (`crates/summonr-proto/src/config.rs`). Expiry is distinct from a digest mismatch. For a ready local permit, `crates/summonr-core/src/core/petitions.rs` claims the row with a conditional update from `pending` to `executing`. This prevents two ordinary permit decisions from both claiming the same pending row. TTL, denial, correction and pact relay have distinct paths. Execution reloads grants for the originating summon and hash, reauthorizes the operation, checks continued bindability and verifies all recorded file evidence. The adapter receives `expected_digest` and checks its observation immediately before mutation.

| Observation or result | Consequence |
|---|---|
| A pinned premise cannot be read, differs in bytes, or a previously bound operation loses binding | `Fail::Stale` and petition `stale`. The intended write is withheld. |
| Adapter reports a target mismatch | `stale` with recorded and current digest information where available. |
| Effect returns successfully | `applied` with output and evidence. |
| Verification cannot establish the postcondition | `unverified`. The effect may already exist. |
| Other execution failure | `failed` with error information. |

`complete_with_replay` in `crates/summonr-core/src/core/resolve.rs` promotes an otherwise returned or abstained root with pending held writes to `Held` before signing. Failure and drift take precedence. A pact callee retains its original outcome. A waited root run ending `held` exits **6**. For a successful petition-decision RPC, `src/cli/invoke.rs` returns **11** if any decision failed or was unverified, otherwise **5** if any was stale, otherwise **0**. An authorization refusal at RPC entry can instead return **4**. A permit has its own record. It does not rewrite the earlier signed run outcome. Tests for changing a premise while leaving the target alone are in `crates/summonr-core/src/core/petition_tests.rs`.

The compare and the side effect need resource-specific atomic support to constitute a compare-and-swap. In particular, a separate command that returns a resource digest followed by an actuator command leaves an interval for external mutation. A conditional SQLite claim serializes claimants within the core. It cannot exclude independent writers to an external service.

### 5. Three-valued control, abstention and grounded argumentation

#### 5.1 Three distinct domains

The condition evaluator has `Truth::True`, `Truth::False` and `Truth::Unknown`. The argument evaluator returns strings `in`, `out` and `undecided`. The run-state machine includes `Outcome::Held`. These are three different domains. In particular, comparing the known string `undecided` with `'in'` yields **false**, not unknown. A ritual must explicitly route an undecided argument to review. The ordinary condition evaluator cannot infer this policy from a string.

```text
  model reply -> schema check -> abstain_if
                                   | false       -> available output
                                   | true / U    -> withheld output
                                   v
            conditional read -> K3 evaluation -> explicit branch
                                      |
                    author chooses admissible arguments and attacks
                                      v
                          data.arg_grounded
                          /       |       \
                        in       out      undecided
                         |        |          |
                    data.switch or if, with explicit policy mapping
                         |        |          |
                    candidate   reject   return a review verdict OR
                                         reach a held operation
                                                  |
                       grant + binding + hold rules -> petition
                                                  |
                                      root may end Held

  A K3-dependent write can also be forced into review without any graph.
```

This is a composition pattern. `data.arg_grounded` does not consume a special three-valued graph format. Its inputs must be materializable. A withheld argument cannot simply be interpolated into a list.

#### 5.2 Strong Kleene evaluation

Use $F<U<T$ in the truth order. Conjunction is minimum, disjunction maximum, negation exchanges the extremes and fixes $U$. The symbols `&&`, `||` and `!` below are mathematical shorthand. The ritual grammar spells the operations `and`, `or` and `not`. See `crates/summonr-ritual/src/ritual/expr.rs` and `book/src/language/expressions.md`.

| $x$ | $y$ | $x\land y$ | $x\lor y$ | $\neg x$ |
|---|---|---|---|---|
| true | true | true | true | false |
| true | unknown | unknown | true | false |
| true | false | false | true | false |
| unknown | true | unknown | true | unknown |
| unknown | unknown | unknown | unknown | unknown |
| unknown | false | false | unknown | unknown |
| false | true | false | true | true |
| false | unknown | false | unknown | true |
| false | false | false | false | true |

The table describes successful evaluations. `eval3` represents epistemic absence via `None`. A type mismatch, illegal path, size failure or exhausted predicate budget is a separate error. A skipped step's null output is distinct from an abstained step's withheld output. A false left operand of `and` or true left operand of `or` short-circuits. An unknown left operand requires evaluating the right side because it might decide the result. In particular $x\lor\neg x=U$ when $x=U$. A Boolean rewrite to a constant would change the program.

`is_unknown(c)` returns true exactly for $U$. `if_unknown(c, fallback)` returns the decided value or evaluates the fallback. Resolving a truth value need not remove the provenance of a decision. The runtime separately tracks model influence, abstention influence and partial failure.

| Construct | True | False | Unknown |
|---|---|---|---|
| `if` condition | `then` | `else` | `unknown` branch if present, otherwise `Fail::Withheld` |
| Assertion lowered to a branch | Pass | Assertion failure | `Fail::Invalid` |
| `data.switch` at the current `when` | Select that `then` and stop | Try next case | Stop immediately, use `unknown` or raise `Fail::Withheld` |
| `abstain_if` | Abstain | Return output | Abstain |

Only exhausting the switch cases without a selected or unknown guard leads to `else`. A later true case cannot override an earlier unknown. The special switch evaluation in `crates/summonr-core/src/exec.rs` evaluates the chosen arm and tracks dependencies of the conditions it examines.

For `all(x in xs: predicate)` and `any(x in xs: predicate)` the evaluator binds each element and folds over truth values. These rows cover every finite multiset of successfully evaluated predicate values.

| Predicate results | `all` | `any` |
|---|---|---|
| Empty | true | false |
| Only true | true | true |
| Only false | false | false |
| Only unknown | unknown | unknown |
| True and unknown | unknown | true |
| False and unknown | false | unknown |
| Both true and false, with or without unknown | false | true |

An unknown list operand propagates unknown in a condition. A known non-list is an error. A decisive false for `all` or true for `any` ends the traversal. Otherwise a remembered unknown dominates the empty-fold identity. The evaluator decrements the shared iteration budget as it binds items. Parsing limits nested quantifiers to three levels through `MAX_QUANT_DEPTH`. See `Expr::Quant` in `crates/summonr-ritual/src/ritual/expr.rs`.

#### 5.3 Withholding and partial failure

`AbstainEnv` exposes the current step's own `output` to `abstain_if`. The executor evaluates it against a parsed model response. Anything except a successfully evaluated false abstains, with evaluation errors separately mapped to failure. `abstainable_record` constructs a `StepRecord` with `StepStatus::Abstained` and null output. `withheld_reason` exempts `status` and `kind` at this guard, then blocks reads of withheld data. The evaluator can treat a conditional read as unknown. A direct value read is an error path. Replacing the output with a fabricated default at the lookup boundary would destroy this distinction.

A withheld read stops its frame without retry or fallback. Non-owner event views suppress abstained content. See `crates/summonr-core/src/core/grants_tests.rs` and `book/src/language/outcomes.md`. A frame can continue far enough to route an unknown. In `finish_main`, when the root frame is marked abstained and the main path succeeded or stopped with `Fail::Withheld`, the result is `{"withheld":true}` with `Outcome::Abstained`. The ordinary return expression and output schema are bypassed on that path. For loop envelopes, `strip_abstained_items` replaces `outputs` with an empty object and `item` with the array index rendered as text, or an empty string for an isolated envelope. A caller can use `steps.ID.values` for returned values. The internal abstention event can contain the original output. Withholding constrains subsequent use and projection. It does not erase provider traffic or privileged records. See `crates/summonr-core/src/exec.rs` and `crates/summonr-backend/src/records.rs`.

The validator also checks for silent loss of failed items. For a named `on_failure: continue` loop, it tracks dependency into a return or write and requires recognized failure handling. Referencing `steps.scan.counts.failed` in a guard or returning the counts can satisfy the check. It recognizes selected patterns for inspecting failed items. This syntactic analysis cannot establish that the response is adequate. The separate `check_abstain_if_write_leaks` analysis issues warnings. See `crates/summonr-ritual/src/ritual/validate.rs` and `on_failure_continue_compile_refusal_and_runtime_partial_failure_hold` in `crates/summonr-core/src/core/grants_tests.rs`.

`on_failure: continue` lets a loop retain failed item outcomes and continue where permitted. The survivor list alone cannot certify completeness. For example, if nine of ten inspections returned “clear” and the tenth failed, a universal predicate over the nine survivors can be true. The computation depends on incomplete work. The executor propagates partial-failure provenance through references and control decisions. A dependent live write is held with `held_by` containing `partial_failure`, even when the value itself is an ordinary Boolean. Abstention dependence similarly contributes `unknown`. Neither mark is a fourth truth value. Inspect the loop handling, `data.switch` path and write guard in `crates/summonr-core/src/exec.rs`.

#### 5.4 Grounded semantics and reinstatement

Let $AF=(A,\rightarrow)$ with $b\rightarrow a$ meaning that $b$ attacks $a$. A set $S$ is conflict-free if no $a,b\in S$ satisfy $a\rightarrow b$, including $a=b$. It defends $a$ if every attacker of $a$ is attacked by some member of $S$. [Dung's characteristic function](https://www.sciencedirect.com/science/article/pii/000437029400041X) is

$$
\mathcal F_{AF}(S)=\{a\in A\mid \forall b\rightarrow a,\;\exists c\in S\colon c\rightarrow b\}.
$$

If $S\subseteq T$, every defense in $S$ is a defense in $T$. Hence $\mathcal F$ is monotone for a fixed graph. Its least fixed point is the grounded extension. Starting with $\varnothing$ admits precisely the unattacked arguments at the first application. Induction preserves conflict-freedom along this sequence. If two newly defended members attacked one another, the previous defending set would have to attack one of them and defend it against that very attacker, contradicting conflict-freedom of the previous set.

The `arg_grounded` implementation in `crates/summonr-ritual/src/stdlib.rs` takes unique nonempty string `arguments`, an `attacks` array of `from` and `to` identifiers, and an optional `target`. Unknown endpoints, duplicate argument identifiers and an absent named target are errors. Duplicate attacks are eliminated before labeling. Let $I_0=O_0=\varnothing$, $U_i=A\setminus(I_i\cup O_i)$, and $P(a)$ be the attacker set. The reference algorithm computes both deltas using the **old** labels.

$$
\begin{aligned}
\Delta O_i&=\{a\in U_i:P(a)\cap I_i\ne\varnothing\},\\
\Delta I_i&=\{a\in U_i:P(a)\subseteq O_i\},\\
I_{i+1}&=I_i\cup\Delta I_i,\qquad O_{i+1}=O_i\cup\Delta O_i.
\end{aligned}
$$

The indexed implementation queues unattacked arguments as IN. Each IN vertex marks its still-undecided targets OUT. Each OUT vertex decrements its still-undecided targets’ counts of remaining attackers. Reaching zero forces IN. These are the same two monotone rules as the reference scan. Each label is forced by its predecessors, and an empty queue leaves no applicable rule. Each vertex is queued at most once and each outgoing edge visited at most once, so labeling takes $O(|A|+|E|)$ time and space after indexing and deduplication. Sorting, JSON construction and serialization have separate costs. `grounded_scan_equivalence` compares whole results with the original implementation on all 512 three-vertex directed graphs, duplicate edges and a 1,000-vertex chain.

The output contains `in`, `out`, `undecided`, `reinstated`, `labels`, `reason`, `has_cycle`, `target_status` and `target_reinstated`. `reinstated` means an IN argument with a nonempty attacker set. It does not assert that a prior run labelled it OUT. An omitted or null target yields null status and false reinstatement. `has_cycle` tests whether residual undecided arguments remain. `reason` is `attack_cycle` or `grounded` accordingly. An externally defeated graph cycle can leave no residue. A downstream argument can remain undecided without itself lying on a cycle.

* For $c\rightarrow b\rightarrow a$, successive rounds admit $c$, reject $b$ and admit $a$. Removing $c$ allows $b$ to defeat $a$. Removing $b$ can conversely release $a$.
* A bare two-cycle and a bare directed three-cycle both have empty grounded IN and OUT sets. Parity can matter under other semantics. This function makes no arbitrary choice between symmetric extensions.
* A policy may interpret membership in $I,O,U$ as $T,F,U$ and require review for $U$. The test `data_arg_grounded_and_switch_drive_zero_mana_tribunal_verdict` in `crates/summonr-core/src/core/grants_tests.rs` explicitly maps `out` to `reject`, `undecided` to `hold_deadlock`, and reinstatement to `hold_reinstated`, with `approve_unattacked` as the remaining case. Those are strings. A real petition requires reaching a held effect.

The function is monotone in the proposed defending set for a fixed graph. It is **non-monotone under changes to the graph**. This distinction explains why losing evidence can increase permission. A decision procedure that checks only whether earlier positive support still exists will miss changes in blockers.

#### 5.5 Verbatim evidence and pruning

The primitive has no quote field, document reader, `quote_verified` flag or implicit pruning stage. It cannot tell whether an argument is an authentic quotation. A policy author can compose a deterministic check before graph construction. For an exact, case-sensitive string policy, require a nonempty quotation $q_a$, an authorized source string $s_a$ and `contains` on the unmodified strings. Retain $A'=\{a\in A:\mathrm{eligible}(a)\land q_a\ne\epsilon\land q_a\subseteq_{\rm substring}s_a\}$ and pass only $E'=E\cap(A'\times A')$. The expression function is in `crates/summonr-ritual/src/ritual/expr.rs`. This is a proposed use of shipped primitives, **not automatic behavior on master**.

Reject or route missing evidence explicitly. Do not pass a removed target to the solver. Do not permanently prune a valid argument merely because a current attacker defeats it. A substring establishes occurrence under the chosen encoding, not faithful attribution, entailment or relevance. If removing an unsupported blocker would authorize an action, an independent evidence-completeness condition should gate the write.

The Scry exporter uses recorded dependency and return annotations. Chronological neighbors alone supply no support. File observations, petition bindings and declared quote sources become outposts. Attack links are exported as `opposes` and negative blockers. An OUT argument has `dead_end: true` and remains eligible for reinstatement. Explicit quarantine, abstention and failed quote verification exclude arguments and their incident attacks. The exporter can consume `arguments_meta` keyed by argument ID and `quote_source` on recorded evidence. It does not establish quotation authenticity. State identifiers use ritual, step and event or argument names across runs. Historical events lacking dependency annotations can produce sparse graphs. The CLI requests up to 5,000 events for the selected run and summarizes children.

### 6. Audit storage, cassettes and verification

#### 6.1 Relational state and transaction boundaries

`Store` wraps a mutex-protected SQLite connection (`crates/summonr-core/src/store.rs`). The core configures WAL and `synchronous=FULL`. The bootstrap DDL and additive migrations in `crates/summonr-core/src/core.rs` must be read together. Migration 20 ensures that schema-19 databases created before the evidence column was introduced receive it. Existing rows retain their prior values and no historical receipt is rewritten. The following schema projection gives keys and fields relevant to verification. It omits unrelated scheduler, session and organizational state. A parenthesized key here denotes a SQLite primary key, not a declaration of foreign-key enforcement.

| Relation | Key | Relevant stored columns and interpretation |
|---|---|---|
| `rituals` | `(name,version)` | `hash, def, created, source_path` |
| `ritual_proposals` | `id` | `caller, submitter, source_hash, name, hash, source, def, review, status, created`. Unique `(caller,source_hash)`. |
| `grants` | `(ritual,grant_json,ritual_hash)` | `created`. The historical hash column is nullable. |
| `summons` | `id` | `parent, series, ritual, version, hash, model, status, outcome, started, ended, done, total, requests, tokens, inputs, essence, result, error, cleanup` and additions including `familiar, cost_microusd, shadow_cost_microusd, principal_id, on_behalf, tool_calls` |
| `events` | `(summon,seq)` | `ts, kind, text, data`. The event sequence is local to its summon. |
| `pool_draws` | `(summon,pool)` | `reserved, at, cost_center, owner, ritual, ritual_hash, caller, epitaph_hash, shadow_cost_microusd, reserved_tokens, reserved_requests, reserved_time_ms` |
| `petitions` | `id` | `summon, ritual, step, operation, effect, arguments, verify, selection, because, status, created, authority, decided, result` plus binding, decision and pact fields including `digest, unbound, expires, held_by, correction, decided_by, evidence_digests` |
| `epitaph_salts` | `(run,part)` | `salt, fp` for retained disclosure and rechecking |
| `epitaphs` | `seq` | `run` unique, `link, body, sig, hash`. The sequence is global to this chain. |
| `audit_log` | `seq` | `ts, actor, action, target, outcome, detail, prev_hash, hash, sig`. Its sequence is independent. |

The event trigger `events_refuse_ended_summon` rejects late inserts for an ended summon, with an epitaph-existence fallback when the run row is absent. `audit_log_no_update` and `audit_log_no_delete` reject ordinary mutation. A principal controlling the database file can evade SQL triggers. The cryptographic check is a separate defense.

```text
  summons fields             events ordered by (summon,seq)
       | fresh salts                    | fresh salt per event
       v                                v
  part fingerprints             count + ordered events root
       +-------------------+------------+
                           v
   audit_log[j] ------> run body v2 <------- ordered child link hashes
   (seq,hash)              | canonical bytes -> SHA-256
                           v
   epitaphs[i-1].hash -> link v1 -----> Ed25519 signature on domain || link
                           |
                           +-- SHA-256(link) -> epitaphs[i].hash -> next prev
                                           |
   audit_log[j] -> ... -> summon.finished(detail.epitaph_seq, detail.epitaph_hash)
                                |
                                +-- next administrative prev_hash

   pending petition + evidence (one INSERT)
             | permit rechecks, adapter action or refusal
             v
   decision + binding -> salted fingerprint -> petition body v3
                                               -> same link v1 chain

   external verifier retains an authenticated head or stronger evidence
   outside the rollback domain of the database, salts and local backups
```

`seal_summon_end_tx` in `crates/summonr-core/src/core/storage.rs` checks watermarks, appends `summon.end`, updates the run to `ended`, writes the epitaph, finalizes pool draws and records `summon.finished` in one transaction. A later petition decision appends its own receipt under a `petition:` identifier. Petition body v3 adds a binding to the previous `decision` fingerprint over `id, summon, status, decided, decided_by, result` and any `correction`. The binding covers operation, digest, unbound, evidence_digests, held_by and arguments, retaining stored JSON text. Legacy v1 and v2 receipts use their historical payloads. The ordinary run body stays at v2 and the link format stays at v1. Pact entries have a separate sealing path. Neither changes a previously signed result (`crates/summonr-core/src/core/epitaphs.rs`). This is atomicity of local bookkeeping. An external actuator can complete before its local result is durably recorded.

#### 6.2 Exact commitments

Let $H$ return lowercase hexadecimal SHA-256, $\Vert$ denote byte concatenation and `\0` a single NUL byte. `canonical_json` in `crates/summonr-proto/src/util.rs` recursively orders object keys, preserves array order and writes JSON scalar encodings. Do not substitute this operation for the raw bytes specified below. `crates/summonr-authority/src/keys.rs` computes the public identifier as SHA-256 hex of the raw 32-byte Ed25519 public key. `crates/summonr-core/src/keys.rs` handles local key persistence.

1. `fingerprint_part` generates a fresh 16-byte salt using the OS randomness source. For stored bytes $b$, the fingerprint is $H(\mathtt{summonr\text{-}fp\text{-}v1}\Vert 0_{\rm byte}\Vert salt\Vert b)$. Store the salt as hex beside the fingerprint. Run pieces are `inputs`, `result`, `error`, `mana` and `cleanup`. The historical SQL column `essence` supplies the bytes for `mana`. Absent pieces use null.
2. The bytes for event $i$ are decimal `seq`, NUL, `kind`, NUL and stored `data`, with an empty string for absent data. The part name is `event:SEQ`. The root is $H(D_{\rm events}\Vert fp_1\Vert\cdots\Vert fp_m)$ with $D_{\rm events}$ equal to `summonr-events-v1\0`. Each $fp_i$ contributes its **hexadecimal text bytes** in sequence order. This is a flat ordered hash. The human-readable `text` and `ts` columns are outside these event bytes.
3. The ordinary run body has `v: 2`, `run`, `parent`, `ritual` with `name,version,hash`, root `caller`, `started`, `ended`, `outcome`, `usage` with `requests,tokens,cost_microusd`, `fingerprints`, child hashes in epitaph order and `audit_head` with `seq,hash`. Let $B_i$ be its canonical bytes.
4. Let $L_i$ be canonical JSON with `v: 1`, `chain: 1`, `seq`, `prev`, `core` and `body`. The last three are the predecessor link hash, core key ID and $H(B_i)$. The genesis predecessor is 64 ASCII zeroes. The stored hash is $H(L_i)$. The stored signature is standard Base64 of Ed25519 over `summonr-epitaph-v1\0` followed by $L_i$. The signature covers the transmitted link bytes, not a verifier's reserialization of an arbitrary equivalent object.
5. The administrative payload independently canonicalizes `v: 1, seq, prev, ts, actor, action, target, outcome, detail`. The database column `prev_hash` supplies `prev`. Its hash is SHA-256 of that payload. Its signature uses `summonr-audit-v1\0` followed by the payload. `summon.finished` binds the run to `epitaph_seq` and `epitaph_hash`. The run body in turn commits to the preceding audit head, avoiding circular hashing.

The byte definitions and checks are in `crates/summonr-core/src/epitaph.rs`, `crates/summonr-core/src/core/epitaphs.rs` and `crates/summonr-core/src/core/audit.rs`. The optional Merkle tree over link hashes uses separate leaf and node domains and promotes an odd trailing node. Its inclusion proof establishes membership under a particular root. It is distinct from the event root and from a claim that the root is current.

#### 6.3 Integrity, availability and freshness

`verify_integrity_on_startup` checks the administrative chain first, then the epitaph chain if that succeeded. It records storage failure on a bad report or error. The operational RPC gate preserves diagnostic access. `summonr audit verify --json` checks the administrative chain and applicable finished-run cross-anchors, with legacy handling in `crates/summonr-core/src/core/audit.rs`. `summonr verify --json` asks the core for `chain_verify`. It checks linkage, signatures, body commitments and available local evidence. A run whose detailed record is gone can be reported under `not_checkable`. The surviving commitment cannot reconstruct deleted plaintext. The regression `w10_chain_verify_distinguishes_logged_prune_from_unexplained_deletion` separates logged pruning from unexplained loss. Logged pruning alone is compatible with success. Any `unexplained_missing` makes the chain report’s `ok` false, including in the CLI envelope’s `data`. The verification result exits 15. The outer envelope concerns RPC completion. Startup uses the failed report to restrict operations. A policy requiring complete retention must additionally reject logged pruning.

For exported evidence, `src/cli/trust.rs` resolves a trusted key and uses `verify_export` or the relevant reveal/bundle path. A verifier must authenticate the expected key independently. Verifying a file with a key supplied solely by that same file is circular. The pure checking functions can operate on exported material without inference. `verify_export` requires a nonempty segment, checks each signed link and its body, checks adjacency inside the segment and enforces the genesis predecessor if the first sequence is 1. It permits a segment beginning later. A valid segment alone cannot demonstrate completeness of the earlier chain. The CLI may still consult the local core to establish key trust. Verification failure has exit **15** on the verification-result paths. A socket or input error is a different failure.

**In-place tampering and rollback are different experiments.** Modify a covered event payload while retaining its signed commitment and the recomputed fingerprint fails. Delete a cross-anchored finished-run audit row while retaining the run and the cross-check can detect the gap. Restore both chains, salts and records to a mutually consistent earlier snapshot and every internal equation can still hold. A signed predecessor chain authenticates a prefix. It does not reveal the greatest prefix ever issued.

Keep a `summonr chain mark` externally and compare it using `summonr verify` with the retained `summonr-mark:v1:SEQ:HASH` argument. Peer witness evidence and RFC 3161 time-stamps provide additional externally checkable commitments when retained independently (`crates/summonr-core/src/core/witness.rs`, `crates/summonr-core/src/tsa.rs`, `book/src/schools/divination/audit-and-evidence.md`). A timestamp attests to existence by a time under the TSA trust policy. It cannot certify that no later state exists. An epitaph mark cannot protect administrative changes made **after** its covered audit head. Retain a separate authenticated audit export or head for that interval. Keeping every copy of a timestamp or mark inside the database being rolled back defeats the freshness check. The test `a_retained_mark_identifies_tail_loss_that_local_verification_cannot` in `crates/summonr-core/src/core/epitaph_tests.rs` exercises this boundary. The TSA path timestamps the current head link hash. Verification against an explicit CA file invokes OpenSSL.

#### 6.4 Necromancy cassettes

`Cassette` contains `cassette_version` and `entries`. `Entry` distinguishes model and tool traffic. `Recording` appends captured successes and failures and saves after entries. `Replay` indexes FIFO queues by request hash. Matching therefore constrains order among identical requests without requiring the entire run to have the same interleaving. See `crates/summonr-backend/src/cassette.rs` and `crates/summonr-backend/src/io.rs`.

| Request | Canonical material for the lookup hash |
|---|---|
| Model v1 | `model, system, user, schema, settings`, plus ordered image SHA-256 values when images are present and applicable resolved `attunement` |
| Model v2, current | The same fields plus `step`. A changed step identity can invalidate an otherwise identical request. |
| Tool | `operation` and rendered `arguments` |

The hashes use `canonical_sha256`. Transport timeouts are not prompt identity. A model hit reconstructs the recorded content, payload and token counts or returns the captured error. A miss reports missing recording without falling back to live inference. For tool reads, replay reauthorizes, uses the recorded queue and calls `reagent::adopt` on successful results to preserve selection state. The outer layer in `crates/summonr-core/src/core.rs` always wraps replay in `Gated::simulate`. Writes are authorized and simulated without consuming a recorded write, observing its postcondition or opening a real petition. Exec effects are refused. This distinction would be lost by examining `Replay::call` alone. Pure operations bypass lookup and execute through `Live.call` after purity classification. An unused-entry warning is distinct from a missing required entry. `complete_with_replay` emits `replay.unused` and strict replay converts an otherwise returned or abstained outcome to `Drifted` if reportable entries remain (`crates/summonr-core/src/core/resolve.rs`).

Read evidence is derived identically from the returned value in live and replayed execution. The evidence hook never canonicalizes, stats or reopens the source. Legacy entries without sufficient bytes or digest return `unpinned`. An instrumented file-adapter test checks that replay makes zero live file calls. The core still accesses its own configuration, database and the cassette. Model image attachments undergo separate byte verification at send time, so a changed attachment can still fail replay.

Reproduction therefore fixes a definition, inputs, matching traffic, interpreter and relevant configuration. Pure data limits, time checks, applicable list and quantifier bounds and the current authorization policy still operate. A clock deadline, changed implementation or changed grant can change the outcome. A recorded response to a different model hash is not evidence of what a replacement model would say. Treat cassette contents as sensitive plaintext and a request hash as a lookup key. Epitaph signatures do not automatically authenticate an arbitrary cassette file.

### 7. Transmutation and empirical benchmarks

#### 7.1 Separating three interventions

Suppose the input distribution is $\mu$, a model-dependent step samples $Z\sim q_\theta(\cdot\mid X)$ and the rest of the procedure computes $g(X,Z)$. Three interventions change different parts of this system.

| Intervention | Changed object | Evidence needed |
|---|---|---|
| Tightening | Resource ceilings | Workload tails, exhaustion and cleanup behavior |
| Model step-down | Default model and hence potentially $q_\theta$ | New candidate responses on comparable inputs, including abstentions and failures |
| Crystallization | A partial deterministic function $f(X)$ replaces some stochastic work | Independent expectations, historical agreement, explicit behavior outside the supported domain and unchanged authority constraints |

`crates/summonr-core/src/core/transmutation.rs` queries up to 64 recent root `summons` for the specified name and version whose status is `ended`, ordered by descending end time and ID. The default minimum is three. The query measures counts, observed maxima, distinct outputs and consistency of recorded results on repeated inputs. It is not a count of cassette files. A sample with no duplicated input cannot contradict repeatability. `runs_sampled` counts all sampled ended roots and `outcomes` gives their distribution, including failures and exhaustion. Usage maxima include the full sample. `returned_or_held` supplies the eligibility count for minimum sample gates. Output agreement uses available returned or held results.

`model_step_down` as a candidate signal requires `model_dependent` execution, sufficient samples and nonempty model sites. The crystallization signal uses model dependence, sample count and deterministic agreement on repeated recorded inputs. `transmutation_propose_step_down` is a core RPC dispatched in `crates/summonr-core/src/core.rs`. The handler authorizes the ritual, loads its latest definition, checks sample sufficiency and rejects an unchanged default model. It edits `def.model`, serializes the definition and calls `propose_ritual_as` with `revises_version` and `revises_hash`. Nested explicit `name` and `one_of` sites retain their choices and appear in `untouched_model_sites`. The proposal reports `paired_assay_verified: false` without paired evidence. This handler neither proves the target cheaper nor runs a paired model comparison as a precondition.

#### 7.2 A defensible differential protocol

The following is an evaluation protocol using available commands. The owner or an orchestrator initiates its stages. There is no unattended optimizer with authority to graduate its own candidate.

1. Freeze the base ritual hash, inputs, expected outcomes or pinned touchstone and relevant provider configuration. Retain original cassettes for regression and authorized observation reuse. Partition development and held-out cases before choosing the replacement.
2. Run comparable assays for the original and candidate. A changed model or prompt normally requires its own authorized generation and recording. Replaying the original answer under a new label would measure the old model. Compare subsequent replays within each pinned condition. Record failures, refusals, abstentions, holds, cost and time alongside correctness.
3. For paired cases define $d_i=\mathbf1[\hat y_{B,i}=y_i]-\mathbf1[\hat y_{A,i}=y_i]$. Then $\bar d=(n_{01}-n_{10})/n$ with $01$ denoting candidate-only success. Report discordant counts separately. An increase in abstention may lower conditional error while reducing coverage. Do not discard abstentions or exhausted runs without specifying the estimand.
4. Submit the candidate via `propose_ritual` or the specialized drafting path. Review the structural diff, historical resource requirements, authority changes and counterexamples. Acceptance and any new grant confirmation remain distinct acts.

`crates/summonr-core/src/core/assays.rs` implements assay execution and comparison. Its ordinary baseline comparison uses default tolerances of 0.05 accuracy drop and 0.10 abstention rise, with a default minimum of 20 cases. The drop and rise comparisons are strict. Incompatible modes, changed touchstones, touchstone errors, failed executions, insufficient fingerprint information, a changed set hash or too few cases can make the comparison inconclusive. A case explicitly expecting abstention can count as correct while still contributing to the abstention rate. `baselines` and `assay_trials` are defined in `crates/summonr-core/src/core.rs`. See also `book/src/schools/alchemy/assays.md`.

`crates/summonr-ritual/src/ritual/diff.rs` distinguishes `Crystallization`, `ManaTightening` and `GeneralRevision`. `is_offline_executable` requires the `pure_deterministic` class and `mana.requests` absent or zero. In `crates/summonr-core/src/core/proposals.rs` the evidence path considers up to 32 recent ended root runs from the base version across all outcomes. The telemetry denominator is all sampled rows. The offline output denominator `historical_runs_checked` counts eligible returned or held cases actually checked with usable inputs and results. An eligible offline candidate can execute against available baseline cases and historical inputs under sealed policy. `Gated::sealed_admits` restricts this route to recognized built-in pure `data` tools (`crates/summonr-backend/src/io.rs`). The comparison reports sample counts, expectation matches, schema validity, mismatches and resource information. A `proof_digest` commits to evidence. Finite agreement does not prove program equivalence.

The owner acceptance path rechecks the base and reviewed content. Risk-widening revisions can require `--confirm`. The proposal itself supplies no authority. A deterministic replacement can still choose a more dangerous destination or weaken review. An effect comparison must therefore accompany the output comparison. See `crates/summonr-core/src/core/proposals.rs`, `crates/summonr-core/src/core/inscribe.rs` and `book/src/schools/transmutation/index.md`.

#### 7.3 What complexity moves

For $n$ calls, let $T_i$ be the model tokens attributable to the replaced site, $c_i$ its non-token overhead and $D_i$ the deterministic evaluation cost. The lifecycle comparison includes development and validation cost $V$.

$$
C_{\mathrm{old}}=\sum_i(c_i+p_iT_i),\qquad
C_{\mathrm{new}}=V+\sum_i D_i+\sum_{i\in\mathrm{fallback}}(c'_i+p'_iT'_i).
$$

Full replacement can reduce **inference requests and tokens at that site to zero**. A fixed lookup on bounded inputs can take $O(1)$ work. Reading an unbounded input of length $m$ still costs $\Omega(m)$ if every byte matters. Arithmetic complexity depends on precision and expression length. An $O(\mathrm{tokens})$ accounting term is not an asymptotic bound on transformer computation. The deterministic procedure embodies previously learned distinctions and trades recurring inference for explicit rules, review and maintenance.

#### 7.4 TAT-QA arithmetic study

The following are **repository-reported results**, transcribed from `book/src/examples/tatqa.md` and cross-checked against `README.md` and the summary constants in `src/cli/tatqa_demo.rs`. The reported design used arithmetic questions from [TAT-QA](https://github.com/NExTplusplus/TAT-QA), a 150-question development sample (seed `20261204`) and a pre-registered 300-question test sample (seed `20261205`). The book reports one test scoring pass, the same local Gemma 4 26B server, temperature zero and official exact match requiring number and scale.

| Method | Exact match | Reported 95% interval | Tokens/question | Seconds/question | Unusable |
|---|---:|---:|---:|---:|---:|
| Direct answer | 53.0% | 47.7–58.7% | 657 | 0.5 | 0 |
| Chain of thought | 57.3% | 52.0–63.0% | 2,912 | 16.3 | 38 |
| Expression plus checked calculation | 78.0% | 73.0–82.3% | 874 | 0.7 | 2 |

The paired counts against chain of thought are 85 candidate-only wins and 23 baseline-only wins. The difference is $62/300=20.67$ percentage points. The token ratio is $874/2912\approx0.3001<1/3$. Direct answering used fewer tokens than either alternative. These figures measure token volume, not a universal dollar-price ratio. The chain-of-thought arm had 38 answers reaching its 16k cap. The expression arm had one invalid and one failed answer. The expression ritual was revised once on development data while the other arms were not tuned there. That asymmetry and the length ceiling are part of the treatment.

The actual interface matters. `examples/tatqa/tatqa.yaml` requests an expression and scale. It calls the configured `cmd.read` operation for `tatqa-calc`. `examples/tatqa/tatqa-calc.py` removes comma, dollar and percent characters, limits the resulting expression to 500 characters, restricts characters and traverses a Python expression AST. It admits numeric constants excluding booleans, unary signs and binary addition, subtraction, multiplication and division. Decimal arithmetic uses precision 40 and rounding to hundredths with `ROUND_HALF_UP`. Division by zero fails. Numeric AST constants are converted through their string values. The checker collects magnitudes from the context and permits auxiliary constants $\{1,2,3,4,12,100,1000\}$. The ritual checks the returned `ungrounded` list and can refuse the result.

A permitted number can come from the wrong row or period. A valid arithmetic expression can have the wrong scale. Grounding by numeric occurrence is weaker than cell-level provenance. This example retains inference and a configured command. It does not demonstrate that the entire task was crystallized into a pure zero-mana operation.

`examples/tatqa/sample-5.json` and `examples/tatqa/gemma-4-26b-sample.cassette.json` cover the first five test questions. `src/cli/tatqa_demo.rs` distinguishes these replay results from `benchmark_300` constants. The integration test `demo_without_model_replays_recorded_tatqa_run_and_exits_0` in `tests/demo_cli.rs` passed on this checkout. Its assertions cover four matches, one refusal, zero live model calls, successful chain verification and cleanup. The bundled material suffices to inspect a demonstration. It cannot independently reconstruct the full 300 paired responses, their confidence intervals or the timing experiment. No new 300-question inference study is claimed here.

### 8. Honest limits and Phase 2 architecture

#### 8.1 Working tree assurance boundary

**Ambient authority.** A process running with the owner's shell capabilities can often bypass the intended interface. Even a separate user can independently modify resources if their ACLs allow it. A reviewer should enumerate writable executable paths, inherited credentials, reachable services and shared working directories. Treat a configured command's classification as part of the trusted policy. The core cannot infer a program's effects merely from a declaration that it reads.

**Evidence is non-monotone.** Consider a policy with a write $w$ defeated by $b$ and a defense $d$ that attacks $b$. With all evidence present, $d$ and $w$ are IN. Remove the premise for $d$ and $b$ can defeat $w$. Now consider a different state in which $b$ is the sole undefeated blocker of $w$. Losing $b$'s evidence can admit $w$. Evidence loss has no uniform direction. A safe policy can require complete observation of mandatory blockers before acting, independently of grounded acceptance. A stale pending petition is refused. It does not recompute an argument graph to discover the decision that would hold under new evidence.

**Self-invalidation.** If a direct write replaces $h_0$ with $h_1$, a dependent decision using the first read still requires $h_0$. A later read can justify a separate action on $h_1$ when the mutation explains that observation. Both observations remain in the history. Approving held operations out of order can invalidate one another. A digest cannot detect an unobserved change followed by restoration.

**Evidence coverage.** File pins describe observed bytes. They cannot establish inode continuity, the truth of a statement, or the absence of concurrent edits. Scope analysis may over-approximate for reused names, implicit dependencies and ambiguous frames. External reads without local paths have no automatic file pin. See `book/src/not-built-yet.md` for further limits.

**Recovery and replay.** A local claim does not establish exactly-once delivery to an independent actuator. A restored signed prefix can be valid but obsolete. A replay reproduces captured traffic under current code and policy. A pure step can still exhaust its budget. These limitations concern different resources and require different remedies.

**Terminal interpretation.** The table follows `Outcome::exit_code` in `crates/summonr-proto/src/outcome.rs` for completed executions. A successfully submitted asynchronous request can return before any of these outcomes exists.

| Outcome | Exit |
|---|---:|
| `returned`, `abstained` | 0 |
| `held` | 6 |
| `exhausted` | 10 |
| `cancelled`, `invalid`, `failed`, `interrupted`, `unverified` | 11 |
| `drifted` | 12 |

A caller must inspect the outcome before consuming a result. A request rejected as invalid before execution can exit 2, distinct from a completed run with `Outcome::Invalid`. Similarly a stale petition decision exits 5 on the applicable decision path and a failed verification result exits 15. See `src/cli/invoke.rs`, `src/cli/trust.rs` and `book/src/language/outcomes.md`.

#### Implementation checks for the working tree

The [hardening report](astra-hardening-report.md) records workspace counts, regressions and remaining limitations. The following checks exercise the claims above in the inspected workspace. They use test fixtures. The subscription and demo tests require permission to create local sockets. No live provider is required for these commands.

```sh
cargo test --offline --locked -p summonr-ritual --lib
cargo test --offline --locked -p summonr-backend --lib -- cassette:: io::
cargo test --offline --locked -p summonr-core --lib -- \
  pure_mana_tests pinned_read_evidence data_arg_grounded audit::tests \
  agent_socket::tests epitaph_tests transmutation::tests
cargo test --offline --locked -p summonr-core --lib -- \
  on_failure_continue_compile_refusal unknown_branch_runs \
  abstained_output_is_in_the_record writes_that_depend decided_operand \
  end_to_end_model_to_code
cargo test --offline --locked --test demo_cli \
  demo_without_model_replays_recorded_tatqa_run_and_exits_0
```

These are regression checks for specific behaviors. They do not constitute an adversarial evaluation of a deployment or a replication of the reported test-300 study.

## Phase 2 Roadmap (Compartments & Opaque Handles)

### 8.2 Proposed architecture — no shipped API

This section is a design proposal. Its relations, credentials and state transitions are mathematical objects. They do not name new Rust types, CLI commands, wire fields or SQLite tables on the inspected commit. The “Phase 2” language used for Transmutation in `crates/summonr-core/src/core/transmutation.rs` concerns a different feature. Seere already occurs as a familiar name in `panels/panels-model/tests/fixtures/realm/pandaemonium.yaml`. That fixture provides no blind-handle service.

#### 8.2.1 Information-flow compartments

Represent a confidentiality label by a set of compartments $L\subseteq\mathcal C$ with flow order $L_1\sqsubseteq L_2$ iff $L_1\subseteq L_2$. Let a destination's clearance be $K$. A computation carries a program-counter label $L_{pc}$ and values carry labels $L_i$. The default output label is

$$
L_{\rm out}=L_{pc}\cup\bigcup_i L_i,\qquad
\mathrm{emit}(v,K)\text{ requires }L_{\rm out}\subseteq K.
$$

Raise $L_{pc}$ on branches, including unknown branches, failed-item filters, retries and model-dependent destination selection. A model completion conservatively inherits all supplied context. A provider is an egress destination before it produces any reply. Logs, petition previews, cassettes, diagnostics and exceptions are also destinations. An authority check permitting a file write does not authorize disclosure of every value to that file.

Require a separate integrity policy for endorsements. An enum bounds choices but does not raise a source's trust. A permitted declassification should name the source label, destination, transformation, approving principal and purpose. The release should commit to a specific input version and output. Begin with explicit rejection for unsupported flows and a narrow allowlist of audited reductions. A useful test is paired execution on inputs differing only in high compartments. Low observations must agree except at declared releases. This excludes timing and resource channels unless those observations are also modeled and controlled.

#### 8.2.2 Seere as a blind intermediary

A trusted broker would hold resource contents. A less-trusted orchestrator would receive a random, non-descriptive reference. The broker would associate the reference with an authenticated principal, audience, operation set, resource version, information-flow label, expiry, use bound and revocation epoch. A reference copied from a log would confer no authority without the matching authenticated context. Neither the handle nor the displayed label should embed a pathname, bearer secret or stable digest of low-entropy plaintext.

A blind workflow could allow Seere to nominate two handles for an authorized comparison. The broker would inspect both values and return only an explicitly released predicate. The orchestration model would never receive the underlying bytes. A general comparison interface can nevertheless become an extraction oracle. Restrict allowed predicates, repeated queries and observable errors. Charge disclosure separately from inference cost. Rebinding, renewal, delegation and cross-compartment comparison should each require an explicit policy decision.

Opaque handles alone cannot prevent a broker from mislabelling a result. The broker, classifier and release function become trusted components. A verifier needs evidence of the authorized transformation, while low-clearance logs must avoid reintroducing the hidden content.

#### 8.2.3 Linear use and failure recovery

For a one-use permit $\kappa$ bound to operation $a$, evidence vector $E$ and target version $v$, the intended transition can be written

$$
\kappa(a,E,v)\otimes\mathrm{Ready}(v,E)
\multimap\mathrm{Claimed}(j,a,E,v).
$$

Here $j$ is a durable invocation identity. The issuer must forbid contraction of the credential. If expiry or cancellation may discard unused credentials, the operational rule is **affine** (at most once). Exact linear accounting requires a recorded terminal disposition even for abandonment. Proof objects in a language cannot prevent duplication of a serialized byte string. The broker must atomically validate and consume its use right in authoritative storage.

An actuator supporting conditional execution and idempotency would accept $j$ and the expected version. Retries must use the same identity. A crash after the remote effect but before the receipt leaves an indeterminate result. Reconcile by querying the actuator for $j$ or escalate to review. Blindly minting another credential would defeat the invariant. A restored database must not revive consumed credentials. An independently durable epoch or monotonic consumption authority must reject older state even when its signatures still verify.

#### 8.2.4 Acceptance criteria

| Property | Falsifying experiment |
|---|---|
| Compartment confinement | Vary a secret while holding public inputs fixed. Observe an unauthorized change in a public prompt, diagnostic, petition or destination. |
| Handle confinement | Present a valid reference under a different principal, audience or expired epoch and obtain a protected result. |
| Single use | Race two authorized presentations or restore a pre-consumption snapshot and obtain two effects. |
| Evidence coherence | Change a mandatory blocker between decision and commit and observe permission without a fresh adjudication. |
| Recoverable external action | Crash between actuator success and local commit, then observe a duplicate after restart. |
| Independent freshness | Replace local state by a signed older prefix and see it accepted despite a newer externally retained commitment. |

The proposed architecture extends the current distinction between choosing an action and exercising it. Its strongest obligation is end-to-end. A decision is fit for execution only while the principal, permitted information flow, evidence, target version and use right still agree at the resource boundary.
