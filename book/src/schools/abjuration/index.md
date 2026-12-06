# Abjuration, the study of wards

> *To be ignorant and to be deceived are two different things. To be ignorant is to be a slave of the world. To be deceived is to be the slave of another man. The question will always be: Why, when all men are ignorant, and therefore already slaves, does this latter slavery sting us so?*
>
> — R. Scott Bakker, *The Darkness That Comes Before*

Abjuration is Summonr's boundary layer: permissions, budgets, approvals, write guards, and isolation rules enforced in code outside the model. Nothing runs until you grant it, and risky writes pause until you approve their exact arguments and target digest.

## Built today

- **[Authority model](authority.md):** deny-by-default hash-bound grants (`allow`/`disallow`/`--confirm`), held writes (`hold: true` petitions with stale-target detection), and external-effect write `fence`s.
- **Mana:** hard per-run ceilings on `requests`, `tokens`, `cost`, `time`, `tool_calls`, and `items`, including compile-time `mana.requests: 0` checks ([Chapter 5: Mana](../../tutorial/05-mana.md)).
- **Path, egress, and sandbox rules:** `O_NOFOLLOW` relative-path enforcement in [`file`](../../reagents/file.md) and [`sight`](../../reagents/sight.md), HTTP `egress` allow/deny lists in [Configuration](../../runtime/config.md), and [Isolating your agent](../../start/agent-isolation.md).
- **[Operators and RBAC](rbac.md):** dual-layer 6-role SQLite RBAC, pre-execution reagent guards, and `require_independent_reviewer`.
- **[Org charters](org-charters.md):** Phase 1 signed multi-principal org tree rooted at an offline Ed25519 key with live ancestor-chain scope intersection.
- **[What Summonr does not claim](limits.md):** honest security and verification boundaries.

## Next (not built yet)

- **Org tree Phases 2–5** (remote TLS signer, approval routing, offline revocation/recharter, IdP/attestation), **M-of-N quorum approvals**, **per-step petition TTL**, **provenance-aware wards**, and **in-process Wasmtime fuel limits** — see [What is not built yet](../../not-built-yet.md).

## Related work

- **CaMeL** (Debenedetti et al., *"Defeating Prompt Injections by Design"*, [arXiv:2503.18813](https://arxiv.org/abs/2503.18813)) separates a control-flow plan from untrusted data and checks policies before every tool call. Summonr takes a related approach by making the plan a reviewed, reusable **ritual** and enforcing grants, holds, and mana outside the model. Summonr does not yet track the provenance of individual values *(next: provenance-aware wards)*, and—like CaMeL—cannot stop a prompt injection from biasing the free text a model writes.
