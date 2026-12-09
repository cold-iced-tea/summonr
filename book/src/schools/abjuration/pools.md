# Spending pools

**Mana** caps one run. A **spending pool** caps many: a standing budget for `cost`, `tokens`, `requests`, and/or `time` over a rolling window, declared by the owner in `config.yaml`.

```yaml
pools:
  compute:
    cost: "$50"            # optional monetary budget (declare at least one of cost/tokens/requests/time)
    tokens: 500000         # optional token budget over the window
    requests: 200          # optional model-request budget over the window
    time: 2h               # optional wall-clock time budget over the window
    every: 30d             # a rolling window: whole days (30d) or a duration (12h)
    warn_at: [50, 80]      # optional percentage watermarks (default [50, 80]; [] disables)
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

Every draw in `pool_draws` records the pool's optional `cost_center` and `owner`, along with the run's `ritual`, exact `ritual_hash`, `caller`, `reserved_microusd`, and—atomically when the run ends—the sealed `epitaph_hash` and reported `shadow_cost_microusd`. Query the ledger with `summonr pool draws [POOL]` (filterable via `--pool`, `--cost-center`, `--caller`, `--ritual-hash`, and `--limit`, or keyword `pool`, `cost-center`, `caller`, `ritual-hash`, `limit`; RPC `pool_draws`).

## Shadow costs (transaction costs)

Declare shadow-cost rates under `shadow_costs:` in `config.yaml` to surface the human and operational friction of noisy rituals:

```yaml
shadow_costs:
  petition_review_usd: 0.50     # per held petition filed by a run
  retry_usd: 0.05               # per step retry event
  validation_failure_usd: 0.25  # per failed trial in experiment judge/weigh
```

- **Reported, never charged against pools.** Shadow costs are recorded on `summons`, on `pool_draws`, and summed in `summonr pool list`, and they are added to `mean_total_cost_microusd` when `experiment weigh` ranks variants. They are **never deducted from a pool's `remaining_microusd`** or a sweep's `max_cost`, so a pool's remainder always reflects real money.

## Watermarks (`warn_at:`)

Each pool defaults to `warn_at: [50, 80]` (percentages of any declared budget dimension: `cost`, `tokens`, `requests`, or `time`). The first time a pool crosses each threshold within its rolling window, Summonr:

- Appends a structured `pool.watermark` event onto the run that crossed it (sealed into the run's epitaph).
- Appends a signed `pool.watermark` warning entry to `audit_log`.
- Shows the crossed watermark in `summonr pool list` (and `watermarks` in `pool list --json`).

**No change in behaviour:** crossing a watermark is purely a signal—going over budget still ends the run as `exhausted`, and nothing switches models automatically. Set `warn_at: []` on a pool to disable watermarks.

## How a pool binds

- **At dispatch,** a run's ceiling for each declared dimension (`cost`, `tokens`, `requests`, `time`) becomes the smallest of its own `mana` and the remainder of every pool that matches it. From there the run's meter enforces it like any `mana` cap: work past the ceiling ends the run as `exhausted` (exit `10`).
- **Remainder** = budget, minus what runs that ended within the window spent, minus what still-running runs have reserved (regardless of when they started).
- **Reservations.** A run reserves its ceiling for each declared dimension when it starts, under one lock, so parallel runs can't overspend `cost`, `tokens`, `requests`, or `time`, and keeps that reservation until it ends even if it runs longer than the window. When it ends, each reservation becomes its recorded usage, counted in the rolling window by when the run ended. A ritual without a per-run `mana` cap on a dimension reserves the pool's whole remainder while it runs, so set per-run `mana` caps on rituals that share a pool and should run in parallel.
- **Unpriced models are refused under `cost:` pools,** exactly as under `mana.cost`: a run with a cost ceiling refuses a model without a `pricing:` entry, before dispatch. Pools that bound only `tokens`, `requests`, or `time` do not require `pricing:`.
- **Children draw through their root.** A child run already charges every ancestor's meter.
- **Free work still runs.** A dry `cost` pool refuses paid model requests and priced operations, not deterministic steps that cost nothing.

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

`pool list --json` gives the same in micro-dollars (including `kind`, `owner`, `cost_center`, `expires`, `expired`, `killed`, and `shadow_cost_microusd`). `summonr pool draws [POOL]` (`--pool`, `--cost-center`, `--caller`, `--ritual-hash`, `--limit`) prints the cadastral draw ledger, and `summonr pool kill NAME` stops new draws against a pool. A run's `summon.start` event records each pool it drew from, the pool's remainder at that moment, and what the run reserved.

## Limits

- **One request can overrun.** Summonr learns a prompt's size only after inference, so the last request admitted under a `cost` or `tokens` pool can use more than the pool had left; every run after it is refused. Cap generation with `max_output_tokens` and keep prompts bounded to keep the overrun small. See [Not built yet](../../not-built-yet.md).
- **Rolling windows,** not calendar months.

Next: [What Summonr does not claim](limits.md) · Back to [Abjuration](index.md).
