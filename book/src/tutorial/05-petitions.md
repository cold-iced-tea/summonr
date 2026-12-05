# 5. Petitions

Reading notes is safe once granted; writing files is where mistakes stick. Mark a write step `hold: true` and Summonr pauses that write as a **petition** (an approval request waiting for the owner's hand).

> **Note:** `hold: true` is opt-in per write step. A granted write step without `hold: true` runs immediately.

## Hold a file write in `morning-brief.yaml`

Update `morning-brief.yaml` to draft `/tmp/briefs/brief.md` with `file.write_text` and `hold: true`:

```yaml
language_version: 1
ritual: morning-brief
description: Classify a note and hold writing brief.md for owner approval.
inputs:
  note: {type: string}
model: ollama/qwen3:4b
settings: {temperature: 0}
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: "/tmp/briefs"}}
essence: {requests: 1, tokens: 2000, tool_calls: 4, time: 60s}
steps:
  - id: classify
    model:
      instructions: >-
        Classify the note as urgent (outage/data loss), normal (routine), or abstain (too vague).
        Return JSON with priority and a short reason.
      prompt: "${inputs.note}"
      schema:
        type: object
        additionalProperties: false
        required: [priority, reason]
        properties:
          priority: {type: string, enum: [urgent, normal, abstain]}
          reason: {type: string}
      abstain_if: output.priority == "abstain"
  - id: save
    operation: file.write_text
    arguments:
      root: "/tmp/briefs"
      path: "brief.md"
      text: "# Morning brief\n\n- Priority: ${steps.classify.output.priority} (${steps.classify.output.reason})\n"
    hold: true
return:
  priority: "${steps.classify.output.priority}"
  petition: "${steps.save.output.petition}"
```

Create `/tmp/briefs`, inscribe the ritual, grant `file.write_text` on `/tmp/briefs`, and run it *(pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server)*:

```console
$ mkdir -p /tmp/briefs
$ summonr inscribe morning-brief.yaml --replace
$ summonr allow morning-brief --from file --select write_text --on root=/tmp/briefs
$ summonr run morning-brief --arg note="Production database root partition is at 96% and backups just failed." --wait
{
  "petition": "p-91a1c279891ee9881eca07be2aa51c11",
  "priority": "urgent"
}
* ELEGY AT REST (returned) · 00:00 · 1 requests · 114 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

The run finishes without writing `brief.md` and returns the pending petition ID (`p-…`).

## Inspect and permit the petition

List pending petitions with `summonr petition`:

```console
$ summonr petition
* 1 PETITIONS AWAIT
  p-91a1c279891ee9881eca07be2aa51c11  ·  0s ago
    One held action by "morning-brief" in run "s-392740916bff382236af4dec8af3899f": file.write_text
    Arguments: {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n- Priority: urgent (Critical infrastructure risk: imminent risk of database outage due to disk space exhaustion combined with a failure in the recovery mechanism (backups).)\n"}
    Permitting authorizes this request only. The core checks the recorded and current grants before acting.
             bound to missing
             Critical infrastructure risk: imminent risk of database outage due to disk space exhaustion combined with a failure in the recovery mechanism (backups).

  permit: summonr petition permit ID...   or   summonr petition permit all
  deny:   summonr petition deny ID...     or   summonr petition deny all
```

Notice two things:

- **What you see for a file write:** today `summonr petition` prints the raw JSON `Arguments`—including the **full `text`** to be written, not a unified diff.
- **`bound to missing`:** `brief.md` did not exist yet when the petition was created, so Summonr recorded that the target was absent. Once the file exists, subsequent petitions bind to its SHA-256 digest.

Permit the petition to perform the write:

```console
$ summonr petition permit p-91a1c279891ee9881eca07be2aa51c11
  ✓ p-91a1c279891ee9881eca07be2aa51c11 applied file.write_text {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n- Priority: urgent (Critical infrastructure risk: imminent risk of database outage due to disk space exhaustion combined with a failure in the recovery mechanism (backups).)\n"} reported by the tool
```

`/tmp/briefs/brief.md` now exists with the exact text you approved.

## Stale petitions and `deny`

If the target changes after the petition was created, permitting it is refused as **stale** (exit code `5`):

```console
$ summonr run morning-brief --arg note="Please review PR #42 before Friday." --wait
$ printf '# Edited by hand\n' > /tmp/briefs/brief.md
$ summonr petition permit p-f560743e0eb1778e0ea5d0e7013da125
  ≠ p-f560743e0eb1778e0ea5d0e7013da125 stale file.write_text {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n- Priority: normal (Routine request for a code review with a specific deadline.)\n"} file `brief.md` changed since held
```

To discard a pending petition without writing anything, deny it:

```console
$ summonr petition deny p-050cc0cae5acf530b6edbaf67cc22891
  ⊘ p-050cc0cae5acf530b6edbaf67cc22891 denied file.write_text {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n- Priority: normal (This is a routine request for a code review with a specific deadline, but it does not indicate a system failure or data loss.)\n"}
```

Every petition decision—`applied`, `stale`, or `denied`—is sealed onto the receipt chain. Inspect those receipts in [Chapter 6: Receipts and records](06-receipts.md).

---

*Replaces the petitions walkthrough in `getting-started/first-ritual.md`.*
