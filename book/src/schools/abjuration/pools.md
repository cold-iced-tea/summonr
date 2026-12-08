# Spending pools

**Mana** caps one run. A **spending pool** caps many: a standing cost budget over a rolling window, declared by the owner in `config.yaml`.

```yaml
pools:
  compute:
    cost: "$50"            # the budget
    every: 30d             # a rolling window: whole days (30d) or a duration (12h)
    familiars: [seere]     # runs started by these familiars draw from it
    rituals: [nightly-hunt]  # runs of these rituals draw from it
```

A pool with neither `familiars` nor `rituals` applies to every run in the home.

## How a pool binds

- **At dispatch,** a run's cost ceiling becomes the smallest of its own `mana.cost` and the remainder of every pool that matches it. From there the run's meter enforces it like any `mana.cost`: work past the ceiling ends the run as `exhausted` (exit `10`).
- **Remainder** = budget, minus what runs in the window spent, minus what running runs have reserved.
- **Reservations.** A run reserves its ceiling when it starts. When it ends, the reservation becomes its recorded cost, so two runs starting together can't both spend the last dollar. A ritual without `mana.cost` reserves the pool's whole remainder while it runs, so set `mana.cost` on rituals that share a pool and should run in parallel.
- **Unpriced models are refused,** exactly as under `mana.cost`: a run with a cost ceiling refuses a model without a `pricing:` entry, before dispatch. An ended run whose cost is unknown counts at its full reservation.
- **Children draw through their root.** A child run already charges every ancestor's meter.
- **Free work still runs.** A dry pool refuses model requests, not deterministic steps that cost nothing.

Only the owner edits `config.yaml`, so only the owner creates, widens or removes a pool. A pool only ever lowers a ceiling, and a ritual can't opt out of one that matches it.

## Seeing a pool

```console
$ summonr pool list
  compute  $41.20 left of $50 every 30d
      spent $8.30 · reserved by running work $0.50
```

`pool list --json` gives the same in micro-dollars. A run's `summon.start` event records each pool it drew from, the pool's remainder at that moment, and what the run reserved.

## Limits

- **One request can overrun.** Summonr learns a prompt's size only after inference, so the last request admitted under a pool can cost more than the pool had left; every run after it is refused. Cap generation with `max_output_tokens` and keep prompts bounded to keep the overrun small. See [Not built yet](../../not-built-yet.md).
- **Dollars only.** Pools bound cost. Local models priced at `$0` never drain a pool; bound them with per-run `mana.requests` and `mana.tokens`.
- **Rolling windows,** not calendar months.

Next: [What Summonr does not claim](limits.md) · Back to [Abjuration](index.md).
