# 12 · A rented GPU under a hard dollar bound

Rent a GPU on [Vast.ai](https://vast.ai), use it, and always give it back, with a dollar bound the owner sets and Summonr enforces.

Three of Summonr's building blocks carry this example:

- **Commands** (`config.yaml` → `commands:`). The owner fixes the search query, the image and the price ceiling. An agent chooses only the offer and the instance ID, and a `params` limit bounds each one.
- **A priced operation** (`costs:`). `vast-rent` is declared at $1.00: the $0.50/hour search ceiling times the ritual's 2-hour `mana.time`. Summonr charges the $1.00 to the run and its pool before `vastai create` runs, and refuses the rental if that would pass a limit.
- **A spending pool** (`pools:`). All `rented-gpu` runs together may spend $20 in any 30 days.

The ritual destroys any machine it rented in `finally`, whether the work succeeded, failed or ran out of time.

## Files

| File | What it is |
|------|------------|
| `config.yaml` | The owner's commands, price and pool. Merge into `$SUMMONR_HOME/config/config.yaml` |
| `rented-gpu.yaml` | The ritual: search, rent, wait until running, destroy in `finally` |
| `vast-wait.sh` | Polls `vastai show instance` until the machine runs (about 18 minutes at most) |
| `mock/vastai` | A stand-in `vastai` for testing; never contacts Vast.ai |
| `test.sh` | Runs the ritual offline against the mock, in a throwaway home |

## Try it offline

```bash
cargo build && PATH="$PWD/target/debug:$PATH" examples/12-rented-gpu/test.sh
```

It checks three things: a rental is charged and destroyed; a machine that never starts is still destroyed; and a dry pool refuses the rental before anything is rented.

## Use it for real

1. Install the CLI (`pip install vastai`) and run `vastai set api-key …` as the user the Summonr core runs as. The key stays in the CLI's own config, never in a ritual.
2. Merge `config.yaml` into your config, with the absolute path to `vast-wait.sh`. Change the search, image and price to suit you, and keep `costs:` at least the hourly ceiling times the ritual's `mana.time`.
3. Inscribe and grant:

   ```bash
   summonr inscribe examples/12-rented-gpu/rented-gpu.yaml
   summonr allow rented-gpu --from cmd --select read  --on command=vast-offers
   summonr allow rented-gpu --from cmd --select read  --on command=vast-wait
   summonr allow rented-gpu --from cmd --select write --on command=vast-rent
   summonr allow rented-gpu --from cmd --select write --on command=vast-destroy
   ```

4. Add your work after the `up` step, as steps or a child ritual that uses the instance, for example by serving a model and calling it.

## What it does not promise

- **The declared price is a ceiling, not a bill.** Summonr doesn't read Vast.ai's billing. The bound holds only while the search caps the hourly rate and `mana.time` caps the lifetime.
- **Destroy needs the core alive.** If the hall loses power mid-run, the machine keeps billing until someone destroys it. Check `vastai show instances --label summonr` after an outage.
- **Storage and bandwidth cost extra** on Vast.ai and aren't in the declared price.
