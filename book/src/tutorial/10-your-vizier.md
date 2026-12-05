# 10. Your vizier

Every chapter so far built one piece of the boundary. **Today you build the first version of your vizier: a named familiar with two rituals. The always-on coordinator it grows into is where Summonr is heading.** Pick a name that fits how you work (the example below uses `nightjar`; use whatever name you want). Naming matters because every receipt, held action, and charter in Summonr is attributed to that identity.

What you build today:

- a named familiar with its own Ed25519 key (and an optional signed [org charter](../schools/abjuration/org-charters.md) when using organization mode);
- access to `morning-brief` (which classifies notes and holds writing `brief.md` as a **petition**);
- access to `pending-brief` (a read-only ritual that summarizes what is waiting for your sign-off);
- an MCP connection (`summonr mcp --name nightjar`) so your agent can run both rituals, inspect its own held actions (`list_held_actions`), and hand decisions back to you.

## Hand this to your agent

> Read [For agents](../start/for-agents.md) and [MCP reference](../cli-mcp/mcp.md).
>
> 1. Ensure Chapter 6's `morning-brief.yaml` (using `mana: {requests: 1, tokens: 2000, tool_calls: 4, time: 60s}` and `hold: true` on `file.write_text`) is inscribed (`--replace --json` if continuing from Chapter 9 in the same `SUMMONR_HOME`).
> 2. Write `pending-brief.yaml` (`model: ollama/qwen3:4b`, `settings: {temperature: 0}`, `mana: {requests: 1, tokens: 2000, time: 60s}`, zero tool grants) that takes `held_json: {type: string}` and returns `{count: integer, summary: string}` summarizing what is waiting for the owner's approval and what to check before permitting. Inscribe it (`--json`).
> 3. **Stop and ask me to create and name the familiar (`nightjar` or my chosen name), allow `morning-brief` and `pending-brief`, and grant (or `--confirm`) `morning-brief` write access on `/tmp/briefs`. Do not run `familiar new`, `familiar allow`, or `allow` yourself.**
> 4. Once connected over MCP as `nightjar`, run `morning-brief` (`run_ritual` with `name: "morning-brief"`) on an urgent note and wait for it to return, then call `list_held_actions` (which shows `nightjar`'s pending petitions), and pass that JSON string as `held_json` to `run_ritual` (`name: "pending-brief"`). **Stop and hand me the summary and petition ID—do not permit or deny it yourself.**

## What the `pending-brief` ritual looks like

```yaml
language_version: 1
ritual: pending-brief
description: Summarize held petitions waiting for the owner's approval.
inputs:
  held_json: {type: string}
model: ollama/qwen3:4b
settings: {temperature: 0}
mana: {requests: 1, tokens: 2000, time: 60s}
steps:
  - id: summarize
    model:
      instructions: >-
        Summarize the pending held actions for the owner in plain English.
        List how many actions wait, what each would change, and what to check before permitting.
        Return JSON with count (integer) and summary (string).
      prompt: "${inputs.held_json}"
      schema:
        type: object
        additionalProperties: false
        required: [count, summary]
        properties:
          count: {type: integer}
          summary: {type: string}
return:
  count: "${steps.summarize.output.count}"
  summary: "${steps.summarize.output.summary}"
```

## You do this yourself

**Naming your vizier, granting its rituals, and approving its held writes are owner-only decisions** (even if your agent has a same-user shell—see [Isolating your agent](../start/agent-isolation.md)):

1. **Create and name your vizier, and allow its two rituals** (swap `nightjar` for your chosen name):
   ```console
   $ summonr familiar new nightjar
   * FAMILIAR · nightjar
     key        ed25519:aaKIJ_0x99Lah47vVr7Dy8o8JaHdQpkRRpIUgDCerEA
     fingerprint 7b22 b829 c5a9 2059 1823 ce6e 4014 b29d 937e 02c8 9771 c5d3 6af7 1432 df87 8bb7
     key file   /tmp/summonr-home/config/familiars/nightjar.key
   It may call nothing yet: summonr familiar allow NAME RITUAL...

   $ summonr familiar allow nightjar morning-brief pending-brief
   nightjar may call: ["morning-brief","pending-brief"]
   ```
   *(If you run in organization mode, give `nightjar` a signed charter under your summoner key with `summonr org charter familiar nightjar ...` and `summonr org admit`—see [Org charters](../schools/abjuration/org-charters.md).)*
2. **Connect your MCP client as `nightjar`:**
   ```bash
   claude mcp add --scope user summonr -- summonr mcp --name nightjar
   ```
3. **Run the capstone flow** (over MCP, `nightjar` calls `list_held_actions` to fetch its own held petitions; from the CLI below, `summonr petition --json` fetches the same JSON). *(Pasted outputs below come from Gemma 4 26B on a local OpenAI-compatible server)*:
   ```console
   $ summonr run morning-brief --arg note="Production database root partition is at 96% and backups just failed." --wait
   {
     "petition": "p-57f3935598e99c6df3a95e6c9768baec",
     "priority": "urgent"
   }
   * ELEGY AT REST (returned) · 00:00 · 1 requests · 114 tokens
     release    gemma/local-worker: not applicable (stateless HTTP backend)

   $ HELD="$(summonr petition --json)"
   $ summonr run pending-brief --arg held_json="$HELD" --wait
   {
     "count": 1,
     "summary": "There is 1 pending action: saving a morning brief to a file. This action would write a text file detailing an urgent risk of a database outage caused by disk space exhaustion and backup failures. Before permitting, you should verify that the file path is correct and that you intend to save this specific warning to the system."
   }
   * ELEGY AT REST (returned) · 00:00 · 1 requests · 468 tokens
     release    gemma/local-worker: not applicable (stateless HTTP backend)
   ```
4. **Decide the held petition yourself** with `summonr petition` followed by `summonr petition permit p-…` or `summonr petition deny p-…`. **Always review and approve from the raw `summonr petition` arguments and target digest—never approve solely from a model's summary of potentially attacker-influenced input.**

## Checkpoint

Verify that your named familiar (`nightjar`) can call only `morning-brief` and `pending-brief`, that `pending-brief` summarizes the held write cleanly, and that no file is written until *you* inspect `summonr petition` and permit it.

## Next (not built yet)

> **Not built yet:** The pieces below are planned next and are **not implemented** in today's binary (see [What is not built yet](../not-built-yet.md)):
> - **Always-on familiar host & scheduled triggers:** a persistent resident familiar that wakes on a schedule or event without a human opening an MCP session.
> - **Persistent familiar memory:** structured, auditable memory carried across runs rather than passed in on each invocation.
> - **Mana pool and cantrips:** a recurring cross-run budget (**mana pool**) and approved bounded fixes (**cantrips**) a familiar can apply on its own within a tight ceiling.
> - **Communion and the inbox:** a dedicated owner inbox for reviewing summaries, petitions, and proposals from your familiars in one place.

Continue to [After the tutorial: trust escalation](../after-the-tutorial.md) to see how to widen authority safely with evidence.
