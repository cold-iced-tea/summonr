# Rites

A **rite** (plain spelling: `workflow`) coordinates multiple pinned **rituals** across a directed acyclic graph of stages, with explicit **gates** (acceptance checks) and **assumptions** (dependencies that reopen downstream stages when falsified).

## Completion vs. acceptance

Every stage tracks execution (`status`: `pending`, `running`, `completed`, `failed`, `reopened`) separately from acceptance (`gate_status`: `waiting`, `pending_owner`, `accepted`, `rejected`, `invalidated`). A downstream stage becomes ready only when every upstream stage listed in `after:` is both `completed` and `accepted`.

Three gate kinds are supported:

- **`type: owner`**: files an ordinary **petition** (`operation: rite.gate`) so the owner approves or denies the stage via `summonr petition permit` / `deny`.
- **`type: touchstone`**: runs a pinned pure ritual (`mana.requests: 0`) against the stage output.
- **`type: assay`**: runs `summonr assay` against the stage's ritual and accepts only when within tolerance.

## Assumptions as dependencies

Declare assumptions on the rite (`assumptions:`) and reference them from stages (`assumes:`). When an assumption turns out to be false:

```bash
summonr rite falsify RITE_ID ASSUMPTION_ID because "reason"
```

Summonr marks the assumption `falsified`, cancels pending owner-gate petitions on affected stages, and transitions every stage referencing that assumption—plus all transitive downstream stages—to `reopened` with `accepted: false`. Reopening **never** automatically re-runs writes. Once the assumption is re-established (`summonr rite assert RITE_ID ASSUMPTION_ID`), run `summonr rite advance RITE_ID` to execute reopened stages under normal authority and fences.

## Commands

| Keyword form | Plain spelling | Effect |
| --- | --- | --- |
| `rite rehearse FILE [given k=v…]` | `workflow rehearse …` | Compile, pin stages, and preview effects without running |
| `rite start FILE [given k=v…]` | `workflow start …` | Create a durable rite and advance to the first gate |
| `rite advance ID` | `workflow advance ID` | Run ready or reopened stages up to the next gate |
| `rite list` / `rite show ID` / `rite events ID` | `workflow list/show/events` | Inspect active, reopened, and accepted rites |
| `rite falsify ID ASSUMPTION [because T]` | `workflow falsify …` | Falsify an assumption and reopen dependent stages |
| `rite assert ID ASSUMPTION [because T]` | `workflow assert …` | Reinstate an assumption so reopened stages can advance |

Next: [Not built yet: triggers](triggers.md) · Back to [Evocation, the art of calling forth](index.md).

---

*Replaces `concepts/rites.md` and `guides/research-workflows.md`.*
