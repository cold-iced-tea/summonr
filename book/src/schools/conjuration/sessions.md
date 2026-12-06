# Live sessions

A **live session** (`summonr session`, keyword spelling `summonr summon`) is a bounded interactive workspace backed by the core. You give it a **mana** ceiling, a system prompt (**soul**), and SHA-256-hashed **bindings** (snapshotted files or text), iterate on prompts (`bid` / `ask`), trim turns (`lethe` / `forget`), and **inscribe** the refined turns into a permanent **ritual** (saved YAML procedure).

## Open a bounded session

```bash
summonr session --name analyst --model ollama/qwen3:4b --arg requests=10 --arg tokens=50000 --arg time=5m
# Keyword spelling:
summonr summon as analyst through ollama/qwen3:4b given requests=10 tokens=50000 time=5m
```

Only mana keys (`requests`, `tokens`, `time`, `tool_calls`, `items`) are accepted on session open (other `--arg` keys exit `2`). The returned `m-…` ID identifies the session, and the principal that opened it owns it. List, inspect, or close sessions with:

```bash
summonr session list --json
summonr session show m-1234
summonr session close m-1234
```

## Configure soul, bindings, and settings

- **Soul (system prompt):** set or inspect the session's system instructions:
  ```bash
  summonr soul m-1234 "Extract themes and verbatim quotes from interview notes. Stay concise."
  summonr soul m-1234 --file soul.md
  summonr soul m-1234                 # print current soul
  ```
- **Snapshotted bindings:** attach a file or inline text to a named slot. Summonr reads and SHA-256 hashes the content **at bind time** so later edits to the file never mutate the session or any ritual inscribed from it:
  ```bash
  summonr bind m-1234 as notes --file ./interview-notes.txt
  summonr bind m-1234 as rubric --task "Quote verbatim; abstain if unsure."
  ```
- **Tune mid-session (`imbue`):** change model parameters, swap the model, lower existing mana ceilings, or add a ceiling to an uncapped resource:
  ```bash
  summonr imbue m-1234 --set temperature=0 --arg requests=8
  ```

## Ask bounded turns and trim history

Send prompts (`bid`, plain spelling `ask`) against the session's soul, bindings, turn history, and remaining mana. Add `--schema` to enforce a JSON Schema on the reply:

```bash
summonr bid m-1234 "Summarize the main operational theme from the bound notes."
summonr bid m-1234 "Return theme and verbatim quote." \
  --schema '{"type":"object","properties":{"theme":{"type":"string"},"quote":{"type":"string"}},"required":["theme","quote"]}'
```

If a backend omits token usage while a token or cost ceiling is active, the bid fails and further bids stop because remaining mana is unknown.

### Mana meter

After every model turn, Summonr appends a pure one-line status meter to the turn history and records it in the session's turn evidence (following Freehand, arXiv:2612.02442, which showed that surfacing compact usage meters after each turn lowers agent spend without injecting advice):

```text
[summonr] turn 7 | requests 7/50 | tokens 12.4k/200k | cost $0.03/$1.00 | 3 min/30 min
```

Only ceilings declared on the session appear as `used/limit`; uncapped resources show usage alone.

Use `lethe` (plain spelling `forget`) to keep only the last `N` turns (or `0` to clear all turns) while keeping the soul and bindings:

```bash
summonr lethe m-1234 1
```

## Inscribe a session as a ritual

Inscribing requires at least one retained turn, session ownership, and permission to inscribe rituals:

```bash
summonr inscribe interview-summarizer session m-1234
summonr grimoire read interview-summarizer
summonr session close m-1234
summonr run interview-summarizer --wait
```

Each retained bid becomes a model step with its prompt and optional schema; the session supplies the model, settings, mana, and soul; the first step receives the bound snapshots. Once inscribed, each invocation runs with a fresh mana budget and isolated step contexts.

Next: [Pacts](pacts.md) · Back to [Conjuration, the art of calling helpers](index.md).
