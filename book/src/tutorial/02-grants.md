# 2. Grants: refused before you allow

> *“Can a magician kill a man by magic?” Lord Wellington asked Strange. Strange frowned. He seemed to dislike the question. “I suppose a magician might,” he admitted, “but a gentleman never would.”*
>
> — Susanna Clarke, *Jonathan Strange & Mr Norrell*

Real work reads files, repositories, mail, or web pages through **reagents** (scoped tool families). Every non-pure reagent is deny-by-default: a ritual gets nothing until **you** issue a **grant** (`summonr allow`) for one tool within an explicit scope, bound to the ritual's content hash. If the ritual is edited later, its grants pause until you review the diff and confirm the new hash (`--confirm`).

See [The `file` reagent](../reagents/file.md) for all scoped file operations and path-safety rules (`path: ""` for the root directory; `..`, absolute paths, and symlinks are refused).

## Hand this to your agent

> Read [For agents](../start/for-agents.md) and [The `file` reagent](../reagents/file.md).
>
> 1. Draft `morning-brief.yaml` to list and read `/tmp/notes` via `file.list` (`path: ""`) and `file.read_text`, classify each file with `ollama/qwen3:4b` (`settings: {temperature: 0}`), and declare `requires` for both `file` actions on `root: "/tmp/notes"`.
> 2. **MCP-only:** call `compile_ritual` and `propose_ritual`, then stop for me to create `/tmp/notes`, run `proposal accept`, and test the ungranted run (or call `preview_ritual` and `run_ritual` once accepted—expect `not_authorized`, exit `4`). **Separate-user shell:** run `summonr compile morning-brief.yaml` and hand me the file.
> 3. **Stop here for me to run `summonr allow`.** After I grant read access, run `morning-brief` (expect `coffee.txt` `abstained`, `disk.txt` `urgent`), then propose an edited `instructions` string so grants suspend and **stop again** for me to run `--confirm`.

## What the ritual and commands look like

```bash
mkdir -p /tmp/notes
printf 'Production database root partition is at 96%% and backups just failed.\n' > /tmp/notes/disk.txt
printf 'Remember the thing from Tuesday?\n' > /tmp/notes/coffee.txt
```

```yaml
language_version: 1
ritual: morning-brief
description: Read note files from a granted folder and classify each one.
model: ollama/qwen3:4b
settings: {temperature: 0}
reagents:
  file: {select: [list, read_text]}
requires:
  - {reagent: file, action: list, on: {root: "/tmp/notes"}}
  - {reagent: file, action: read_text, on: {root: "/tmp/notes"}}
mana: {requests: 10, tokens: 8000, tool_calls: 20, items: 50, time: 60s}
steps:
  - id: files
    operation: file.list
    arguments: {root: "/tmp/notes", path: ""}
  - id: triaged
    each: entry in steps.files.output.entries
    steps:
      - id: body
        operation: file.read_text
        arguments: {root: "/tmp/notes", path: "${entry.name}"}
      - id: classify
        model:
          instructions: >-
            Classify the note as urgent (outage/data loss), normal (routine), or abstain (too vague).
            Return JSON with priority and a short reason.
          prompt: "${steps.body.output.text}"
          schema:
            type: object
            additionalProperties: false
            required: [priority, reason]
            properties:
              priority: {type: string, enum: [urgent, normal, abstain]}
              reason: {type: string}
          abstain_if: output.priority == "abstain"
return:
  triaged: "${steps.triaged.output}"
```

Before granting, `rehearse` lists the missing permissions and `run` exits `4` (`not_authorized`) before touching the filesystem or calling the model *(pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server configured as `gemma/local-worker`)*:

```console
$ summonr inscribe morning-brief.yaml --replace
Inscribed morning-brief as version 4.
  hash       1df8801b96f2ef29356a4ea935dbe10b8400c2b0269bff511a35db831343dc0d
  files                                  read              file.list · deterministic over live state
  triaged                                pure              each · deterministic
                                         ↳ each iteration spends one item
  triaged/body                           read              file.read_text · deterministic over live state
  triaged/classify                       read              gemma/local-worker · probabilistic
                                         ↳ output is a model's claim; its structure is checked

$ summonr rehearse morning-brief
* REHEARSAL · morning-brief version 4
  hash       1df8801b96f2ef29356a4ea935dbe10b8400c2b0269bff511a35db831343dc0d
  inputs     {}
  model      gemma/local-worker
  mana       {"items":50,"requests":10,"time":"60s","tokens":8000,"tool_calls":20}
  generation cap triaged/classify through gemma/local-worker · 8000 tokens (mana)
  attunement triaged/classify through gemma/local-worker · undeclared
* EFFECTS
  files                                  read              file.list · deterministic over live state
  triaged                                pure              each · deterministic
                                         ↳ each iteration spends one item
  triaged/body                           read              file.read_text · deterministic over live state
  triaged/classify                       read              gemma/local-worker · probabilistic
                                         ↳ output is a model's claim; its structure is checked
* AUTHORITY
  missing file.list on {"root":"/tmp/notes"} into {}
  missing file.read_text on {"root":"/tmp/notes"} into {}
  No inference, tool call, or external action was performed. Model decisions and live tool results stay unresolved.

$ summonr run morning-brief --wait
summonr: ritual `morning-brief` requires authority it has not been granted:
  file.list on root=/tmp/notes
  file.read_text on root=/tmp/notes
  to grant it:
    summonr allow morning-brief --from file --select list --on root=/tmp/notes
    summonr allow morning-brief --from file --select read_text --on root=/tmp/notes
```

## You do this yourself

**The agent builds; you hold authority.** Even if your agent has a shell running as your OS user and *could* run `summonr allow` itself (see [Isolating your agent](../start/agent-isolation.md)), run every `allow` and `--confirm` command yourself.

Grant only `list` and `read_text` on `root=/tmp/notes`:

```console
$ summonr allow morning-brief --from file --select list,read_text --on root=/tmp/notes
Granted morning-brief file.list on {"root":"/tmp/notes"} into {}
Granted morning-brief file.read_text on {"root":"/tmp/notes"} into {}
```

Now let your agent run `morning-brief` (or run it yourself):

```console
$ summonr run morning-brief --wait
{
  "triaged": [
    {
      "effects": [],
      "error": null,
      "interrupted": false,
      "item": "0",
      "outputs": {
        "classify": {
          "priority": "abstain",
          "reason": "The note is too vague to determine the subject matter or its importance."
        }
      },
      "status": "abstained",
      "steps": {
        "body": "returned",
        "classify": "abstained"
      }
    },
    {
      "effects": [],
      "error": null,
      "interrupted": false,
      "item": "1",
      "outputs": {
        "classify": {
          "priority": "urgent",
          "reason": "Critical infrastructure risk: imminent risk of database outage due to disk space exhaustion combined with a failure in the recovery mechanism (backups)."
        }
      },
      "status": "returned",
      "steps": {
        "body": "returned",
        "classify": "returned"
      }
    }
  ]
}
* ELEGY AT REST (returned) · 00:00 · 2 requests · 208 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

After your agent edits `morning-brief.yaml` and re-inscribes it, Summonr suspends the grants (`2 grants suspended for this version`). **You** inspect the diff and confirm the new hash:

```console
$ summonr allow morning-brief --confirm
Review suspended grants for morning-brief at eb1948e6c8c298102f571083c8cbde7c255c48afed883c7f65cca11946a48bf6.
  file.read_text on {"root":"/tmp/notes"} into {}
  file.list on {"root":"/tmp/notes"} into {}
Changes since 49784df57b50b8b4d6ad4cccb8e0cda9d58f8068e4e2a7b5ed268f07a41d89ba
  changed /steps/1/steps/1/model/instructions
    - "Classify the note as urgent, normal, or abstain."
    + "Classify the note as urgent, normal, or abstain. Keep reason under 10 words."
To confirm these grants, run summonr allow morning-brief --confirm --hash eb1948e6c8c298102f571083c8cbde7c255c48afed883c7f65cca11946a48bf6

$ summonr allow morning-brief --confirm --hash eb1948e6c8c298102f571083c8cbde7c255c48afed883c7f65cca11946a48bf6
Confirmed 2 grant(s) for morning-brief at eb1948e6c8c298102f571083c8cbde7c255c48afed883c7f65cca11946a48bf6.
Changes since 49784df57b50b8b4d6ad4cccb8e0cda9d58f8068e4e2a7b5ed268f07a41d89ba
  changed /steps/1/steps/1/model/instructions
    - "Classify the note as urgent, normal, or abstain."
    + "Classify the note as urgent, normal, or abstain. Keep reason under 10 words."
```

Withdraw grants at any time with `summonr disallow morning-brief --from file --all --on root=/tmp/notes`.

Even **after** a folder is granted, path traversal and symlinks stay blocked (`O_NOFOLLOW`). For example, passing `path=../secret.txt` to a granted `file.read_text` ritual fails immediately (exit `11`) without touching the parent directory:

```console
$ summonr run read-note --arg path=../secret.txt --wait
{
  "partial": {}
}
* ELEGY FELL (failed) · 00:00 · 0 requests · 0 tokens
  not authorized: path must be relative with no dot components
```

## Checkpoint

Verify that the ungranted run exited `4`, the granted run triaged `coffee.txt` (`abstained`) and `disk.txt` (`urgent`), and editing the ritual paused grants until you confirmed the new hash.

Next, hand your agent a task to write and propose a ritual of its own in [Chapter 3: Have your agent write one](03-your-agent-writes-one.md).
