# Spending pools

**Mana** caps one run. A **spending pool** caps many: a standing cost budget over a rolling window, declared by the owner in `config.yaml`.

```yaml
pools:
  compute:
    cost: "$50"            # the budget
    every: 30d             # a rolling window: whole days (30d) or a duration (12h)
    kind: production       # production (default) or exploration (for experiment sweep)
    expires: "2027-01-01"  # optional UTC expiry date (YYYY-MM-DD); stops new draws after it
    owner: team-ops        # optional residual claimant / owner recorded on each draw
    cost_center: cc-100    # optional cost center recorded on each draw
    familiars: [seere]     # runs started by these familiars draw from it
    rituals: [nightly-hunt]  # runs of these rituals draw from it
```

A pool with neither `familiars` nor `rituals` applies to every run of its `kind` in the home. A catch-all `production` pool also matches every sweep, so while one exists, every `experiment sweep` is refused (see below).

## Production vs exploration pools (`kind:`)

- **`production` (default):** funds routine runs (`summonr run`, `invoke`, pacts, jobs). Ordinary runs draw only from matching `production` pools and ignore `exploration` pools.
- **`exploration`:** funds R&D experiments (`experiment sweep`). Before a sweep starts any trial, Summonr checks every configured pool whose selectors (`rituals` / `familiars`) match the sweep:
  - If **any matching pool is `production`**, the sweep is **refused before dispatch** so experimental fan-out cannot drain production budgets. Scope your production pools to production rituals/familiars, or sweep a ritual covered only by `exploration` pools.
  - Otherwise, each trial in the sweep draws from every matching `exploration` pool under the same mandatory matching and reservation rules as production runs.
  - A sweep can also pass `max_cost` (e.g. `"$2.50"`) to bound real monetary spend across all trials in that sweep.

## Expiry and kill switch

- **`expires: YYYY-MM-DD`** sets a hard UTC end date on a pool (particularly useful for time-boxed `exploration` pools). Once expired, new runs or sweeps matching the pool are refused (`exhausted`, exit `10`).
- **`summonr pool kill NAME`** (RPC `pool_kill`) immediately stops all new draws against `NAME` and writes a signed `pool.kill` entry to the audit log. Killing a pool is an owner-only act and is **Gated** under [Owner presence](presence.md). Pools are still created, resized, and removed only in `config.yaml`, never over RPC.
- **A kill is permanent** for that pool name: there's no un-kill, and the kill stays on record. To fund the same work again, declare a pool under a new name in `config.yaml`.

## Cost centers and the cadastral draw ledger

Every draw in `pool_draws` records the pool's optional `cost_center` and `owner`, along with the run's `ritual`, exact `ritual_hash`, `caller`, `reserved_microusd`, and—atomically when the run ends—the sealed `epitaph_hash` and reported `shadow_cost_microusd`. Query the ledger with `summonr pool draws` (or RPC `pool_draws`, filterable by `pool`, `cost_center`, `caller`, or `ritual_hash`).

## Shadow costs (transaction costs)

Declare shadow-cost rates under `shadow_costs:` in `config.yaml` to surface the human and operational friction of noisy rituals:

```yaml
shadow_costs:
  petition_review_usd: 0.50     # per held petition filed by a run
  retry_usd: 0.05               # per step retry event
  validation_failure_usd: 0.25  # per failed trial in experiment judge/weigh
```

- **Reported, never charged against pools.** Shadow costs are recorded on `summons`, on `pool_draws`, and summed in `summonr pool list`, and they are added to `mean_total_cost_microusd` when `experiment weigh` ranks variants. They are **never deducted from a pool's `remaining_microusd`** or a sweep's `max_cost`, so a pool's remainder always reflects real money.

## How a pool binds

- **At dispatch,** a run's cost ceiling becomes the smallest of its own `mana.cost` and the remainder of every pool that matches it. From there the run's meter enforces it like any `mana.cost`: work past the ceiling ends the run as `exhausted` (exit `10`).
- **Remainder** = budget, minus what runs in the window spent, minus what running runs have reserved.
- **Reservations.** A run reserves its ceiling when it starts. When it ends, the reservation becomes its recorded cost, so two runs starting together can't both spend the last dollar. A ritual without `mana.cost` reserves the pool's whole remainder while it runs, so set `mana.cost` on rituals that share a pool and should run in parallel.
- **Unpriced models are refused,** exactly as under `mana.cost`: a run with a cost ceiling refuses a model without a `pricing:` entry, before dispatch. An ended run whose cost is unknown counts at its full reservation.
- **Children draw through their root.** A child run already charges every ancestor's meter.
- **Free work still runs.** A dry pool refuses model requests, not deterministic steps that cost nothing.

Only the owner edits `config.yaml`, so only the owner creates, widens or removes a pool. A pool only ever lowers a ceiling, and a ritual can't opt out of one that matches it.

## Priced operations

Some operations cost money without any model call: renting a GPU, acquiring a Colab runtime. Declare their price under `costs:` so cost ceilings and pools see them:

```yaml
costs:
  colab.acquire_runtime: "$0.40"   # any reagent operation, by name
  cmd:vast-rent: "$2.00"           # one command from `commands:`, read or write
```

- **When it's charged:** once the operation is authorized, just before it runs, or when it's held as a petition. Holding commits the run to the spend, and the approval may come after the run has ended. A denied petition stays charged.
- **Refusal:** if the price would pass the run's cost ceiling (its `mana.cost`, an ancestor's, or a pool's remainder), the operation doesn't run and the run ends `exhausted`. Its event says which price and which limit.
- **A declared price is the owner's ceiling, not a measurement.** For a rental billed by the hour, declare the hourly rate times the longest the machine can live, and destroy it in the ritual's `finally`.
- An unauthorized operation is never charged. A simulated write is free.
- `cmd:NAME` must name a command under `commands:`; config load refuses anything else.

[Example 12](https://github.com/cold-iced-tea/summonr/tree/master/examples/12-rented-gpu) rents a Vast.ai GPU this way and destroys it in `finally`.

## Seeing a pool

```console
$ summonr pool list
  compute  $41.20 left of $50 every 30d  [production · cc-100]
      spent $8.30 · reserved by running work $0.50
```

`pool list --json` gives the same in micro-dollars (including `kind`, `owner`, `cost_center`, `expires`, `expired`, `killed`, and `shadow_cost_microusd`). `summonr pool draws` prints the cadastral draw ledger, and `summonr pool kill NAME` stops new draws against a pool. A run's `summon.start` event records each pool it drew from, the pool's remainder at that moment, and what the run reserved.

## Limits

- **One request can overrun.** Summonr learns a prompt's size only after inference, so the last request admitted under a pool can cost more than the pool had left; every run after it is refused. Cap generation with `max_output_tokens` and keep prompts bounded to keep the overrun small. See [Not built yet](../../not-built-yet.md).
- **Dollars only.** Pools bound cost. Local models priced at `$0` never drain a pool; bound them with per-run `mana.requests` and `mana.tokens`.
- **Rolling windows,** not calendar months.

Next: [What Summonr does not claim](limits.md) · Back to [Abjuration](index.md).
