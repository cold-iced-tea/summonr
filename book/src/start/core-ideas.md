# Core ideas

> *The would-be sorcerer alone has faith in the efficacy of pure knowledge; rational people know that things act of themselves or not at all.*
>
> — Gene Wolfe, *The Shadow of the Torturer*

## The philosophy

1. **Processes are written down before they run.** You declare inputs, steps, tools, and ceilings in a versioned file—not ad hoc inside a chat loop.
2. **Authority lives in code outside the model.** The local **core** (daemon) checks permissions, budgets, and approvals; a prompt can never grant itself a tool.
3. **Models judge; code does what has rules.** Parsing, counting, filtering, and arithmetic run in pure deterministic operations; models handle bounded judgment behind a JSON schema.
4. **Every run leaves evidence and data.** Every run that starts appends a signed receipt (**epitaph**) and stores its inputs, payloads, replies, and your approval decisions locally.
5. **Trust widens only with evidence and your yes.** Start bounded with zero grants and held writes; widen only after records and assays justify it, and re-confirm whenever a ritual changes.

## What a ritual is

A ritual is a fusion of a function and a skill.

- **From functions it takes the shape.** Inputs and outputs are typed, and unknown inputs are refused. Rituals compose by calling child rituals, which are pinned to a version. Every version is hashed, a run can be replayed exactly, and the deterministic steps really are deterministic.
- **From skills it takes the know-how.** Like a skill, a ritual packages *how to do something*. An agent can find it (`list_rituals`, `describe_ritual`) and use it without knowing the details. A ritual can also call for judgment through bounded model steps, which no plain function can.
- **What neither has on its own:**
  - A skill is advice: an agent can follow it badly or skip steps. A ritual is enforced: its steps run in order, outside the model.
  - A function knows nothing about authority or cost. A ritual carries its grants (what it may touch), its mana (how much it may spend) and its evidence (a signed record of what happened).

In short: a skill tells an agent what to do; a ritual is what to do, made into a function the agent can't bend. The model supplies judgment inside the bounds, and code holds the bounds.

## How the pieces fit together

> *It is no secret. All power is one in source and end, I think. Years and distances, stars and candles, water and wind and wizardry, the craft in a man's hand and the wisdom in a tree's root: they all arise together. My name, and yours, and the true name of the sun, or a spring of water, or an unborn child, all are syllables of the great word that is very slowly spoken by the shining of the stars. There is no other power. No other name.*
>
> — Ursula K. Le Guin, *A Wizard of Earthsea*

```text
  grimoire (your saved rituals)
     │
     ▼
  ritual (versioned YAML/JSON procedure)
     ├── inputs & mana (hard per-run budget: requests, tokens, cost, time, items)
     └── steps
           ├── data.* op        (pure code: zero I/O, zero grants needed)
           ├── reagent op       (scoped tool: file, git, http, mail, cmd, sight…)
           │      ├── needs a grant (your standing permission for ritual + tool + scope)
           │      └── hold: true ──► petition (pauses write until you permit/deny)
           ├── model step       (fresh context, JSON schema, optional abstain_if)
           └── child ritual     (inherits parent's mana & never widens parent's grants)
     │
     ▼
  every run that starts ──► record (local payloads & logs) + epitaph (signed receipt)

  Around that core:
  • familiars  — named Ed25519 agent identities (see only allowed rituals over MCP)
  • rites      — multi-stage DAG workflows built from rituals, with gates & assumptions
  • pacts      — signed contracts between two cores (grants never cross cores)
  • jobs       — durable multi-worker batch queues (compute-only)
  • sessions   — interactive bounded workspaces that inscribe into rituals
```

## Confusing pairs (X versus Y)

| Pair | Difference |
| --- | --- |
| **reagent** vs **rite** | A **reagent** is a scoped tool family (`file`, `git`, `http`) called by a step; a **rite** is a multi-stage workflow chaining several rituals with gates and assumptions. |
| **ritual** vs **rite** | A **ritual** is one versioned procedure of steps; a **rite** coordinates multiple pinned rituals across stages with acceptance gates. |
| **grant** vs **petition** | A **grant** (`allow`) is standing permission for a ritual to use a tool on a scope; a **petition** (`hold: true`) pauses one specific write for your per-action `permit` or `deny`. |
| **epitaph** vs **record** | A **record** (`elegy`) holds full local inputs, prompts, payloads, and logs; an **epitaph** (`receipt`) is a compact, Ed25519-signed, fingerprint-only proof you can verify without sharing private payloads. |
| **mana** vs **mana pool** *(next)* | **Mana** caps one run (and its children); a **mana pool** *(not built yet)* is a recurring cross-run allowance for a familiar. |
| **familiar** vs **always-on assistant** *(next)* | A **familiar** is a named Ed25519 agent identity with an allowlist of rituals over MCP today; an always-on assistant is planned, with its design not yet settled. |
| **drill** vs **assay** | A **drill** feeds scripted model answers offline to unit-test ritual logic; an **assay** scores a real model against labeled cases (or a touchstone) to baseline and detect drift. |

Next: prove you have the fundamentals in [The Asylum](../asylum/index.md).
