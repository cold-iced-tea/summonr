# Provider attunement and probes

Use `summonr attune PROVIDER/MODEL` to check how an OpenAI-compatible or Ollama
engine behaves before a ritual relies on it. The owner declares schema and seed
behavior in `config.yaml`. The probe records observations and prints suggested
YAML for owner review. Editing the configuration is a separate owner action.
[Provider configuration](reference/config.md#provider-attunement)

## Check a Loom provider

For a Loom endpoint that ignores OpenAI's `response_format`, begin with
`schema: none`. Schema-free model steps can run. Preview and run start refuse
steps on this provider that require a schema.

```yaml
providers:
  loom:
    kind: openai
    url: http://127.0.0.1:8080
    max_output_tokens: 1024
    attunement:
      schema: none
```

Use your endpoint URL and a model it serves. Run either form below. The
plain spelling with `--json` prints the report as a JSON envelope.

```bash
summonr attune loom/qwen
summonr probe loom/qwen --json
```

If the report observes `prompt` and you want schema-dependent steps to run,
set `schema: prompt` for the provider or for that model under
`attunement.models`. Summonr then puts the schema in the prompt and checks the
response locally. That behavior depends on the model following the prompt.

## Read the report

| Probe | What it measures |
| --- | --- |
| `output_cap` | When `max_output_tokens` is configured, asks for a short reply at that exact generation limit. An accepted request establishes that the engine accepts the parameter value. |
| `schema` | Runs three trials with a required marker key. A matching object with the schema in the backend parameter observes `enforced`. A matching object only with the schema in the prompt observes `prompt`. If both placements fail validation, the trial observes `none`. Disagreement makes the result inconclusive. |
| `seed` | Compares two replies with the same seed and one with a different seed. Different replies for the same seed observe `ignored`. Equal same-seed replies with a different third reply observe `honored`. Three identical replies are inconclusive. |

Stronger observed behavior is reported as `exceeds` in the orders
`none < prompt < enforced` and `ignored < honored`. A weaker observation is a
`mismatch`. These small trials provide evidence about the tested engine and
model. The owner's declaration governs future runs.

Each core admits one attunement probe at a time. A second probe gets exit 5 while the current probe runs. A probe uses at most 10 inference requests. Its token mana is 4,000 plus
the configured output cap, when present. The report contains the engine
fingerprint, request count, reported token usage, and cost in microdollars when
known. Failed attempts count against request mana. Use `summonr elegy SUMMON`
to inspect the report and per-request evidence. Combined prompt and output
usage is known after inference. [Total-token ceiling](not-built-yet.md)

| Exit | Meaning |
| --- | --- |
| `0` | No mismatches and no inconclusive declared capabilities. |
| `2` | Invalid invocation or unsupported backend kind. |
| `3` | Unknown provider. |
| `4` | Caller lacks authority. |
| `5` | Core is at its active summon limit. |
| `8` | Core unavailable or engine unreachable on the first request. |
| `10` | Mana exhausted. A partial report is available. |
| `11` | Probe cancelled or the core could not persist the record. |
| `12` | At least one mismatch. |
| `13` | At least one declared capability is inconclusive and none mismatched. |

A completed report appears in `data` with `ok: true` even when its probe
verdict produces a nonzero exit. The same exit code is in `data.exit_code`.

## Allow a familiar to probe

Grant the named familiar access to the provider from the owner's terminal.
The grant covers models served under that provider name. Existing ritual and
pact permissions are separate. After the grant, the familiar can call
`attune_provider` with `{"model":"loom/qwen"}` from `summonr mcp --name codex`.

```bash
summonr familiar allow codex attuning loom
summonr familiar withdraw codex --attune loom
```

Use the second command when the familiar no longer needs access. Both
`attuning PROVIDER` and `--attune PROVIDER` work with either action. Owner
stdio MCP sessions can call the tool directly. Signed familiar sessions use
the same probe limits and record the familiar as the caller. Anonymous
Streamable HTTP MCP sessions cannot use this tool.
