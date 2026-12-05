# What Summonr does not claim

Summonr gives you concrete, code-enforced boundaries and verifiable local evidence. Being explicit about what it **does not** guarantee is just as important.

- **No third-party security audit or compliance certification.** Summonr has not undergone an external security audit, penetration test, or SOC 2 / ISO 27001 certification. Its audit bundles and RBAC controls produce structured evidence; compliance remains the operator's responsibility.
- **Not an OS sandbox for same-user shell agents ([issue #35](https://github.com/cold-iced-tea/summonr/issues/35)).** The local core authenticates `core.sock` by OS user credentials. An agent with shell access running as your OS user can talk directly to `core.sock` or read local key files. Isolate shell-capable agents in a separate OS user or container/sandbox, or expose Summonr over MCP without shell access.
- **Local-verification limits without an external anchor.** A local `summonr verify` proves no row inside the database was altered after signing, but an attacker with full filesystem access could roll back the entire SQLite file or truncate its tail unless you anchor `summonr chain mark` externally (a peer `witness`, an RFC 3161 TSA timestamp, or an out-of-band log).
- **Evidence proves what the core recorded, not that a remote model was honest.** An epitaph or pact delivery proves the core's recorded inputs, outputs, and hashes were not tampered with afterward. It cannot prove what weights a remote provider actually ran, nor can it prove a third-party tool's side effect succeeded beyond what the tool reported (unless observed afterward).
- **Per-run mana, not an agent's whole conversation.** **Mana** caps the rituals Summonr runs, per run. It does not meter an external agent's own chat loop with its LLM provider, and a recurring cross-run **mana pool** is [not built yet](../not-built-yet.md).
- **Cooperative cancellation and exclusive acceptance, not exactly-once inference.** `summonr stop` cancels the local run and kills local command process groups, but cannot guarantee a remote HTTP inference server stops computing immediately. Shared jobs guarantee exclusive result acceptance, not exactly-once model calls across crashes or expired leases.
- **Opt-in holds and opt-in TLS.** Granted writes without `hold: true` execute immediately. `summonr listen` and `summonr mcp http` send signed payloads over plain HTTP unless `tls: {cert, key}` is configured in `config.yaml`.

---

*Replaces `governance/index.md` and `governance/deterministic-boundaries.md`.*
