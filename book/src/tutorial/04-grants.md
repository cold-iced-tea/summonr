# 4. Grants

Until now `morning-brief` only accepted text passed on the command line. Real work reads files, repositories, mail, or web pages through **reagents** (scoped tool families). Every non-pure reagent is deny-by-default: a ritual gets nothing until you issue a **grant** (`summonr allow`) for one tool within an explicit scope, bound to the ritual's content hash.

## Prepare a notes folder

Create a small folder with two notes (replace `/tmp/notes` with any directory path you like):

```bash
mkdir -p /tmp/notes
printf 'Production database root partition is at 96%% and backups just failed.\n' > /tmp/notes/disk.txt
printf 'Remember the thing from Tuesday?\n' > /tmp/notes/coffee.txt
```

## Declare `reagents` and `requires`

Update `morning-brief.yaml` to list and read files from `/tmp/notes` using the `file` reagent (`file.list` and `file.read_text`):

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
essence: {requests: 10, tokens: 8000, tool_calls: 20, items: 50, time: 60s}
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

Note that `file.list` takes `path: ""` for the root directory itself—dot components (`.` and `..`), absolute paths, and symlinks under `root` are refused.

## Rehearse and see the refusal before granting

Inscribe version 4, rehearse it, and try running it before granting anything *(pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server configured as `gemma/local-worker`)*:

```console
$ summonr inscribe morning-brief.yaml --replace
Inscribed morning-brief as version 4.
  hash       1df8801b96f2ef29356a4ea935dbe10b8400c2b0269bff511a35db831343dc0d
  files                                  read              file.list · deterministic over live state
  triaged/body                           read              file.read_text · deterministic over live state
  triaged/classify                       read              gemma/local-worker · probabilistic
                                         ↳ output is a model's claim; its structure is checked

$ summonr rehearse morning-brief
* REHEARSAL · morning-brief version 4
  hash       1df8801b96f2ef29356a4ea935dbe10b8400c2b0269bff511a35db831343dc0d
  inputs     {}
  model      gemma/local-worker
  essence    {"items":50,"requests":10,"time":"60s","tokens":8000,"tool_calls":20}
  generation cap triaged/classify through gemma/local-worker · 8000 tokens (essence)
  attunement triaged/classify through gemma/local-worker · undeclared
* EFFECTS
  files                                  read              file.list · deterministic over live state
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

The ungranted run exits with code `4` (`not_authorized`) before touching the filesystem or calling the model.

## Grant the exact scope and run

Grant only `list` and `read_text` on `root=/tmp/notes`, then run:

```console
$ summonr allow morning-brief --from file --select list,read_text --on root=/tmp/notes
Granted morning-brief file.list on {"root":"/tmp/notes"} into {}
Granted morning-brief file.read_text on {"root":"/tmp/notes"} into {}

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

Notice that item 0 (`coffee.txt`) abstained while item 1 (`disk.txt`) returned `urgent`. An abstention inside an `each` marks that item `abstained` without failing the whole batch.

## Edit the ritual and review paused grants (`--confirm`)

Standing grants bind to the ritual's **content hash**, not just its name. Edit `morning-brief.yaml`—for example, change `instructions` to `"Classify the note as urgent, normal, or abstain. Keep reason under 10 words."`—and re-inscribe:

```console
$ summonr inscribe morning-brief.yaml --replace
```

Summonr saves version 5 with a new hash and warns: `2 grants suspended for this version. Review with summonr allow morning-brief --confirm.` Trying `summonr run morning-brief --wait` now exits `4` again until you review the diff and confirm the new hash:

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

Now `summonr run morning-brief --wait` runs again under the confirmed grants. To withdraw grants at any time, run `summonr disallow morning-brief --from file --all --on root=/tmp/notes`.

---

*Replaces the grants walkthrough in `getting-started/first-ritual.md`.*
