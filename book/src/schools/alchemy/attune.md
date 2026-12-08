# Attune

`summonr attune PROVIDER/MODEL` (flag/plain spelling: `summonr probe PROVIDER/MODEL`) probes a live OpenAI-compatible or Ollama backend to test whether its actual behavior matches the owner's `attunement:` declarations in [Configuration and providers](../../runtime/config.md#http-model-providers). The probe records observations and prints suggested YAML for owner review—editing `config.yaml` remains an explicit owner action.

## Run a probe

```bash
summonr attune ollama/qwen3:4b
summonr probe local/qwen --json
```

## What each probe measures

| Probe | How it tests |
| --- | --- |
| `output_cap` | When `max_output_tokens` is configured, sends a short request at that exact generation cap to verify the server accepts the parameter. |
| `schema` | Runs three trials with a required marker key. Matching JSON via the backend's structured-output parameter observes `enforced`; matching JSON only when placed in the prompt observes `prompt`; failing both observes `none`. Trial disagreement is `inconclusive`. |
| `seed` | Compares two replies with the same seed and one with a different seed. Different replies for the same seed observe `ignored`; matching same-seed replies with a different third reply observe `honored`; three identical replies are `inconclusive`. |
| `context` | For Ollama providers, reads `/api/show` (`model_info.*.context_length` and any loaded `num_ctx`), reports `context_window` on the probe output, compares against any declared `context`, and includes `context: <tokens>` in the suggested `attunement:` YAML. |

Stronger observed behavior is reported as `exceeds` (`none < prompt < enforced` and `ignored < honored`); weaker behavior is a `mismatch`.

## Bounds and exit codes

Each probe is bounded to at most **10 inference requests** and **4,000 tokens plus `max_output_tokens`** (when set). The report records the engine fingerprint, request count, reported token usage, and estimated cost in microdollars when pricing is configured. Inspect per-request evidence with `summonr record SUMMON`.

| Exit | Meaning |
| --- | --- |
| `0` | No mismatches and no inconclusive declared capabilities |
| `2` | Invalid invocation or unsupported backend kind |
| `3` | Unknown provider |
| `4` | Caller lacks authority |
| `5` | Core is at its active summon limit |
| `8` | Core unavailable or engine unreachable on the first request |
| `10` | Mana exhausted (partial report preserved) |
| `11` | Probe cancelled or storage error |
| `12` | At least one declared capability mismatched |
| `13` | At least one declared capability was inconclusive (none mismatched) |

With `--json`, a completed probe returns `ok: true` with the verdict and `exit_code` inside `data`.

## Allowing a familiar to probe

A named **familiar** (an Ed25519-authenticated agent identity) cannot probe providers by default. Grant and revoke per-provider probe access from the owner's CLI:

```bash
summonr familiar allow codex attuning local
summonr familiar withdraw codex --attune local
```

Once allowed, the familiar can call the `attune_provider` MCP tool (`{"model": "local/qwen"}`) under the same 10-request bound. Anonymous Streamable HTTP MCP sessions cannot probe.
