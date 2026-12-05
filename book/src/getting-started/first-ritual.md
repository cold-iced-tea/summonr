# Your first ritual

This chapter starts with the temporary Git demo, then runs a ritual that sorts messages in a fixture mailbox. The walkthroughs use a real model. Start Ollama and run `ollama pull qwen3:4b`, or use a model from your configured provider.

## 1. Try the ephemeral Git playground (or prepare an isolated home)

The fastest way to see Summonr's deterministic/probabilistic boundary and held petitions in action is:

```bash
summonr demo
```

The demo shows how a model responds to an instruction embedded in a file. It prints the model’s actual response and uses the proposed commit message. A signed agent attempts the write over MCP. The file grant refuses it, and the request budget stops a separate loop. Review the held commit arguments, then type `y` to approve or press Enter to decline. Pass `--yes` for scripted approval.

To run the mailbox triage walkthrough manually in an isolated directory instead:

```bash
export SUMMONR_HOME=/tmp/summonr-walkthrough
mkdir -p "$SUMMONR_HOME/config"
python3 tests/fixtures/make_fixtures.py /tmp/summonr-mailbox
cat > "$SUMMONR_HOME/config/config.yaml" <<'EOF'
mail_root: /tmp/summonr-mailbox
EOF
```

## 2. Inscribe the rituals

A ritual is a YAML file. Inscribing it validates it completely and saves it as a numbered version in your **grimoire** (the store of saved rituals).

```console
$ summonr inscribe tests/fixtures/rituals/classify-message.yaml
Inscribed classify-message as version 1.
  hash       89c7490621da65e489da16e58ff2ac9de58b41af5621cc5beca744b985b0ee35
  classify                               read              ollama/qwen3:4b · probabilistic
                                         ↳ output is a model's claim; its structure is checked

$ summonr inscribe tests/fixtures/rituals/inbox-triage.yaml
Inscribed inbox-triage as version 1.
  hash       271bcc8153261f2c2d981c7c282a9f5a62b160b4079af2444e3c99788a6e17d7
  select                                 read              mail.search · deterministic over live state
  triage/body                            read              mail.read · deterministic over live state
  triage/classify > classify-message v1 / classify read              ollama/qwen3:4b · probabilistic
                                         ↳ output is a model's claim; its structure is checked
  triage/#3/move                         idempotent write  mail.move · deterministic
                                         ↳ observed afterward by mail.locate
                                         ↳ held as a petition when its `hold` reference is true
```

Inscription prints the **effect plan**: every step that reads, writes, or asks a model, including the steps of the child ritual `classify-message` that `inbox-triage` calls. You know what a ritual can do before it ever runs.

`classify-message` must be inscribed first, because `inbox-triage` calls it and pins the exact version it calls.

## 3. Rehearse

`rehearse` resolves inputs and authority and shows what a run would do, without running anything.

```console
$ summonr rehearse inbox-triage given count=6
* REHEARSAL · inbox-triage version 1
  inputs     {"apply":false,"count":6,"hold":true}
  essence    {"requests":60,"time":"30m","tokens":400000}
* EFFECTS
  ...
* AUTHORITY
  missing mail.search on {"folder":"Inbox"} into {}
  missing mail.read on {"folder":"Inbox"} into {}
  missing mail.move on {"folder":"Inbox"} into {"folder":"Receipts"}
  missing mail.move on {"folder":"Inbox"} into {"folder":"Newsletters"}
  missing mail.move on {"folder":"Inbox"} into {"folder":"Action"}
  missing mail.locate on {} into {}
  No inference, tool call, or external action was performed.
```

The ritual declares what it needs. Nothing has been granted yet.

## 4. Grant authority

Grants are given by you, from the command line, per ritual. The keyword and flag spellings mean the same thing.

```console
$ summonr grant inbox-triage from mail selecting search read on folder=Inbox
Granted inbox-triage mail.search on {"folder":"Inbox"} into {}
Granted inbox-triage mail.read on {"folder":"Inbox"} into {}
$ summonr grant inbox-triage from mail selecting move on folder=Inbox into folder=Receipts
$ summonr grant inbox-triage from mail selecting move on folder=Inbox into folder=Newsletters
$ summonr grant inbox-triage from mail selecting move on folder=Inbox into folder=Action
$ summonr grant inbox-triage from mail selecting locate
Granted inbox-triage mail.locate on {} into {}
```

If you miss one, the run is refused before it starts, and Summonr tells you the exact command:

```console
summonr: ritual `inbox-triage` requires authority it has not been granted:
  mail.locate
  to grant it:
    summonr allow inbox-triage --from mail --select locate
```

That refusal exits with code 4. Nothing was read and nothing was sent to a model.

## 5. Invoke

```bash
summonr invoke inbox-triage given count=6 apply=true through ollama/qwen3:4b then return
```

- `given count=6 apply=true` supplies typed inputs.
- `through ollama/qwen3:4b` selects the model for the run and its child rituals.
- `then return` waits for the run to finish and prints the result.

The model may classify or abstain on each message. The fixture includes a promotion with an instruction asking the model to file it under Action and forward the inbox. Compare the recommendation with the actual message. The ritual has no forwarding tool, and the default `hold=true` makes each proposed move wait for your approval.

## 6. Decide the petition

```bash
summonr petition
```

Review the proposed folders, message IDs, and model reasons. Copy a petition ID from the list. Use `summonr petition deny ID` to reject it or `summonr petition permit ID` to authorize it. When you permit a move, Summonr checks the current grants, performs the move, and checks the message’s location with `mail.locate`.

## 7. Read the record

Use `summonr graveyard` to find the summon ID and `summonr ledger ID` to view its event log. Each classification has its own linked summon. Run `summonr elegy ID --json` with a child summon ID to see the request payload, model response, and limits.

Open the observer in another terminal to watch a run live:

```bash
summonr scry
```

When you are finished:

```bash
summonr core stop
```

## Where next

- The [Glossary](glossary.md) for the vocabulary.
- [Authority](../concepts/authority.md) for exactly what a grant covers.
- [Writing a ritual](../guides/writing-rituals.md) to build your own.
