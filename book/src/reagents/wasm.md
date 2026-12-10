# WebAssembly (`wasm`) reagents

Capability-sandboxed WASI WebAssembly modules declared under `wasm_reagents:` in `config.yaml`. Before every invocation, Summonr verifies the `.wasm` binary magic header (`\0asm\x01\0\0\0`) and its pinned 64-character lowercase `sha256` digest, clears the child environment completely (`env_clear`), runs the configured WASI runtime in its own process group with a wall-clock timeout and bounded stdout cap, and exchanges JSON over stdin/stdout (`{"tool": "...", "arguments": {...}}`).

## Operations

Operations are declared by the owner in `config.yaml` under `wasm_reagents.<reagent>.tools.<tool>`:

| Configured field | Effect | Purpose |
| --- | --- | --- |
| `effect: pure` | pure | Deterministic WASI computation; requires no standing grant and spends no mana. Only in a sealed sandbox: with `preopen_dirs` or a custom `runtime`, a tool declared `pure` is treated as `write`. |
| `effect: read` | read | Read-only WASI tool; requires an unscoped grant. |
| `effect: write` *(default)* | write | Mutating WASI tool; requires an unscoped grant, simulated in `--simulate`/`--replay`. |

## Grant scope keys

- `effect: pure`: no grant required.
- `effect: read` / `effect: write`: **unscoped**—must be granted with empty `on` and `into` (scoped `on`/`into` grants are refused):

```bash
summonr allow my-ritual --from my_wasm --select transform
```

## Held-write binding

Wasm reagent writes have **no built-in target-digest binding adapter**. Holding a wasm write requires explicit `unbound: true` on the step (`hold: true`, `unbound: true`).

---

*New reference page (previously undocumented in the book).*

Next: [Conjuration, the art of calling helpers](../schools/conjuration/index.md).
