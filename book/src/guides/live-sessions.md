# Tutorial: Live summons and inscription

A live summon gives you a session in which to try a prompt, read the reply, and ask again. In this tutorial you will keep one bid, inscribe it as a named ritual, and invoke that ritual after closing the session.

## 1. Open a bounded session

Choose a name, a model, and an essence budget. Start Ollama and run `ollama pull qwen3:4b` before opening the session.

```bash
SUMMONR_HOME=$(mktemp -d)
export SUMMONR_HOME

summonr summon as analyst through ollama/qwen3:4b given requests=10 tokens=50000 time=5m
# Equivalent flag spelling:
# summonr session --name analyst --model ollama/qwen3:4b --arg requests=10 --arg tokens=50000 --arg time=5m
```

Use the returned `m-…` ID wherever you see `SESSION_ID` below. `summonr summon show SESSION_ID` shows the turns and usage. The principal that opened the session owns it. Sessions saved before ownership was recorded belong to the local core owner.

## 2. Give the session a soul (system prompt)

Set or replace the session's system instructions from text or a file:

```bash
summonr soul SESSION_ID "You extract themes and verbatim quotes from interview notes. Stay concise."
# or from a file:
# summonr soul SESSION_ID --file soul.md
```

Calling `summonr soul SESSION_ID` without new text prints the current system prompt.

## 3. Attach snapshotted bindings

Bind files or inline text to named slots. Summonr reads and SHA-256 hashes the content **at bind time**, storing that exact snapshot in the session (later edits to the file do not change the session or any ritual inscribed from it):

```bash
cat > "$SUMMONR_HOME/interview-notes.txt" <<'EOF'
Speaker A: "The hardest part wasn't the software; it was getting three departments to agree on what 'urgent' meant."
Speaker B: "Once we wrote down the checklist, response time dropped in half."
EOF

summonr bind SESSION_ID as notes --file "$SUMMONR_HOME/interview-notes.txt"
# or bind inline text:
# summonr bind SESSION_ID as rubric --task "Quote verbatim; abstain if unsure."
```

During interactive turns, every bound snapshot is included in the system prompt alongside the `soul`.

## 4. Tune settings or budget mid-session

Use `imbue` to adjust model parameters, swap the model, or lower existing essence ceilings. You can also add a ceiling to an uncapped resource.

```bash
summonr imbue SESSION_ID --set temperature=0 --arg requests=8
```

## 5. Ask bounded turns (`bid` / `ask`)

Send prompts against the session's `soul`, bound snapshots, prior turn history, and remaining essence. You can also enforce a JSON Schema on a turn's reply (`--schema`):

```bash
summonr bid SESSION_ID "Summarize the main operational theme from the bound notes."

# Enforce structured JSON output:
summonr bid SESSION_ID "Return theme and verbatim quote." \
  --schema '{"type":"object","properties":{"theme":{"type":"string"},"quote":{"type":"string"}},"required":["theme","quote"]}'
```

If the backend omits token usage under a token or cost ceiling, the bid fails and further bids stop because the remaining budget is unknown.

## 6. Trim turns before inscribing (`lethe` / `forget`)

`lethe` keeps only the most recent `N` turns (or clears all turns when given `0` or no count) while keeping the `soul` and `bindings`:

```bash
summonr lethe SESSION_ID 1      # keep only the final structured turn
# summonr lethe SESSION_ID 0    # clear all turns (run `bid` again before inscribing)
```

Inscription requires at least one retained turn. Here the final bid supplies the prompt and schema for a one-step ritual.

## 7. Inscribe and invoke the ritual

Give the ritual its own name, then read the definition that was saved. Inscribing a session requires ownership of the session and permission to inscribe rituals, including when the ritual name is new.

```bash
summonr inscribe interview-summarizer session SESSION_ID
summonr grimoire read interview-summarizer
```

Each retained bid becomes a model step with its prompt and optional schema. The session supplies the current model, settings, essence budget, and system instructions. The first step receives the bound snapshots. With several steps, each makes its own call in an isolated context. Earlier replies stay in the session history.

Now close the session and call the saved ritual by name. The run has a fresh budget and returns the final step’s output.

```bash
summonr summon close SESSION_ID
summonr invoke interview-summarizer then return
summonr core stop
```
