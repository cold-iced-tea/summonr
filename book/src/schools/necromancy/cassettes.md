# Cassettes (record and replay)

> *The past is never dead. It's not even past.*
>
> — William Faulkner, *Requiem for a Nun*

A **cassette** is a JSON recording of one live **summon** (run): every model attempt (both successes and failures) and every non-pure tool read. Replaying a cassette runs the ritual offline without contacting the model backend or reading live files, and **all writes are simulated**.

## Record a live run

```bash
summonr run morning-brief --arg note="Production DB disk at 96%" --arg extra=true \
  --record brief.cassette.json --wait
```

You can also record over MCP with `record_ritual` and replay with `replay_ritual`.

## Replay offline (`--replay` and `--strict`)

```bash
# Default replay: warns on unused recorded entries, exits 0 if the run finishes
summonr run morning-brief --arg note="Production DB disk at 96%" --arg extra=false \
  --replay brief.cassette.json --wait

# Strict replay: turns unused recorded entries into `drifted` (exit 12)
summonr run morning-brief --arg note="Production DB disk at 96%" --arg extra=false \
  --replay brief.cassette.json --strict --wait
```

- **Unused entries:** if the ritual takes a shorter path (or changed after recording) and leaves recorded entries unused, plain `--replay` prints a warning and exits `0`; `--strict` (keyword spelling: `strict`) ends the run with outcome `drifted` (exit `12`).
- **Missing entries:** if the ritual asks for a model call or tool read that is not in the cassette, replay fails rather than silently hitting the live backend.
- **Drift checks:** replay warns `drift not checked during replay` because no live model backend is contacted.

Next: [Alchemy, the craft of testing and refining](../alchemy/index.md) · Back to [Necromancy, the art of raising the dead](index.md).
