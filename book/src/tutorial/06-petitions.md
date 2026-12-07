# 6. Petitions

> *Before the law sits a gatekeeper. To this gatekeeper comes a man from the country who asks to gain entry into the law.*
>
> — Franz Kafka, “Before the Law”

Reading notes is safe once granted; writing files is where mistakes stick. Mark a write step `hold: true` and Summonr pauses that write as a **petition** (an approval request waiting for the owner's hand), recording the full JSON arguments and the target file's digest. If the target changes before you approve, permitting is refused as **stale** (exit `5`).

> **Note:** `hold: true` is opt-in per write step. A granted write step without `hold: true` runs immediately. See [Ritual format](../language/ritual-format.md) and [The `file` reagent](../reagents/file.md).

## Hand this to your agent

> Read [For agents](../start/for-agents.md) and [The `file` reagent](../reagents/file.md).
>
> 1. Draft `morning-brief.yaml` to classify one `note` and write `/tmp/briefs/brief.md` via `file.write_text` with `hold: true`, returning `{priority, petition}`.
> 2. **MCP-only:** call `compile_ritual` and `propose_ritual`, then stop for me to create `/tmp/briefs`, run `proposal accept`, clear Chapter 2's suspended `/tmp/notes` grants (`disallow`), and grant `file.write_text` on `/tmp/briefs`. **Separate-user shell:** run `summonr compile` and hand me the file.
> 3. Once I confirm the grant, call `run_ritual` (`name: "morning-brief"`) with `"Production database root partition is at 96% and backups just failed."` (expect `returned`, `brief.md` not yet written).
> 4. **Stop and hand me the `petition` ID (`p-…`) and `run_id` (`s-…`).** (Over MCP you can inspect it with `list_held_actions`, but you cannot permit or deny it.)

## What the ritual and commands look like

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
mana: {requests: 1, tokens: 2000, tool_calls: 4, time: 60s}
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

*(Pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server)*:

```console
$ mkdir -p /tmp/briefs
$ summonr inscribe morning-brief.yaml --replace
$ summonr run morning-brief --arg note="Production database root partition is at 96% and backups just failed." --wait
{
  "petition": "p-91a1c279891ee9881eca07be2aa51c11",
  "priority": "urgent"
}
* ELEGY AT REST (returned) · 00:00 · 1 request · 114 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)
```

The run finished (`returned`), with the write **held**—`brief.md` has not been written yet.

## You do this yourself

**Granting writes and permitting petitions are strictly owner decisions.** Even if your agent has a same-user shell and *could* run `summonr allow` or `summonr petition permit` (see [Isolating your agent](../start/agent-isolation.md)), run these yourself:

1. **Clear Chapter 2's suspended grants (if continuing in the same `SUMMONR_HOME`) and grant `file.write_text` on `/tmp/briefs`** before your agent runs the ritual (Summonr refuses new `allow` calls with exit `5` while older grants on `morning-brief` are suspended):
   ```bash
   summonr disallow morning-brief --from file --all --on root=/tmp/notes
   summonr allow morning-brief --from file --select write_text --on root=/tmp/briefs
   ```
2. **Inspect the held write** (`summonr petition` prints the full `text` to be written and `bound to missing` when the file does not exist yet—once the file exists, petitions bind to its SHA-256 digest):
   ```console
   $ summonr petition
   * 1 PETITIONS AWAIT
     p-91a1c279891ee9881eca07be2aa51c11  ·  0s ago
       One held action by "morning-brief" in run "s-392740916bff382236af4dec8af3899f": file.write_text
       Arguments: {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n- Priority: urgent (Critical infrastructure risk: imminent risk of database outage due to disk space exhaustion combined with a failure in the recovery mechanism (backups).)\n"}
       Permitting authorizes this request only. The core checks the recorded and current grants before acting.
                bound to missing
                Critical infrastructure risk: imminent risk of database outage due to disk space exhaustion combined with a failure in the recovery mechanism (backups).

     permit: summonr petition permit ID...   or   summonr petition permit all through p-91a1c279891ee9881eca07be2aa51c11
     deny:   summonr petition deny ID...     or   summonr petition deny all
   ```
3. **Permit the petition** to write `/tmp/briefs/brief.md`:
   ```console
   $ summonr petition permit p-91a1c279891ee9881eca07be2aa51c11
     ✓ p-91a1c279891ee9881eca07be2aa51c11 applied file.write_text {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n- Priority: urgent (Critical infrastructure risk: imminent risk of database outage due to disk space exhaustion combined with a failure in the recovery mechanism (backups).)\n"} reported by the tool
   ```
4. **Optionally test `stale` (exit `5`) and `deny`**:
   ```console
   $ summonr run morning-brief --arg note="Please review PR #42 before Friday." --wait
   $ printf '# Edited by hand\n' > /tmp/briefs/brief.md
   $ summonr petition permit p-f560743e0eb1778e0ea5d0e7013da125
     ≠ p-f560743e0eb1778e0ea5d0e7013da125 stale file.write_text {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n- Priority: normal (Routine request for a code review with a specific deadline.)\n"} file `brief.md` changed since held
   $ echo $?
   5

   $ summonr petition deny p-050cc0cae5acf530b6edbaf67cc22891
     ⊘ p-050cc0cae5acf530b6edbaf67cc22891 denied file.write_text {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n- Priority: normal (This is a routine request for a code review with a specific deadline, but it does not indicate a system failure or data loss.)\n"}
   ```

## Checkpoint

Verify that `/tmp/briefs/brief.md` did not exist until *you* ran `summonr petition permit`, and save the run ID (`s-…`) for [Chapter 7: Receipts and records](07-receipts.md).
