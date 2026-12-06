# 7. Receipts and records

> *The Moving Finger writes; and, having writ,*<br>
> *Moves on: nor all thy Piety nor Wit*<br>
> *Shall lure it back to cancel half a Line,*<br>
> *Nor all thy Tears wash out a Word of it.*
>
> — Omar Khayyám, *Rubáiyát*, trans. Edward FitzGerald

Every **summon** (run) that starts leaves two kinds of records in the local **core** (daemon), regardless of outcome (`returned`, `abstained`, `exhausted`, `failed`, `invalid`, `cancelled`, `unverified`, `interrupted`, or `drifted`), and every petition decision appends its own sealed entry:

- An **elegy** (`summonr record RUN`) and **ledger** (`summonr logs RUN`): full local inputs, model payloads, token usage, petitions, and chronological events.
- An **epitaph** (`summonr receipt RUN`): a compact, fingerprint-only summary signed with the core's Ed25519 key (`summonr identity`) and linked into a hash chain, verifiable without exposing private prompts or file contents. *(A pre-run missing-grant refusal—exit `4`—or invalid input creates **no** run epitaph and **no** `audit_log` row; `audit_log` records finished summons, governance mutations, and RBAC/org/authentication refusals.)*

See [Outcomes and exit codes](../language/outcomes.md) for receipt verification exit codes (`15` on failure).

## Hand this to your agent

> Read [For agents](../start/for-agents.md) and [Outcomes and exit codes](../language/outcomes.md).
>
> 1. **MCP-only:** using the run ID `s-…` from Chapter 6, call `get_record(run_id: "<RUN>")` and report the token usage and held-write event back to me; stop and hand me the CLI verification commands below (`summonr receipt`, `summonr verify`, `summonr chain mark`, `summonr identity`, `summonr receipt export`) because chain export and verification are owner CLI commands.
> 2. **Separate-user shell:** hand me the exact commands below to run in my own `SUMMONR_HOME` and verify `tampered.json` exits `15`.

## What the commands and outputs look like

*(Outputs below from the Gemma 4 26B run in Chapter 6)*:

```console
$ summonr record s-392740916bff382236af4dec8af3899f
* INCIPIT · VAo s-392740916bff382236af4dec8af3899f
  ritual     morning-brief · version 1 · cf3e204eb5aa2e073c29df35ce8c01bf03490c269677ba46159c4f68ebbf8bb2
  model      gemma/local-worker
  inputs     {"note":"Production database root partition is at 96% and backups just failed."}
  mana       {"requests":1,"time":"60s","tokens":2000,"tool_calls":4}
  petition   p-91a1c279891ee9881eca07be2aa51c11 file.write_text {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n- Priority: urgent (Critical infrastructure risk: imminent risk of database outage due to disk space exhaustion combined with a failure in the recovery mechanism (backups).)\n"} (applied)
* LEDGER
  +00:00.0 > morning-brief version 1 invoked
  +00:00.0 - classify: inference admitted · generation cap 2000 (mana)
  +00:00.3 ~ classify through gemma/local-worker: 65 tokens in, 49 out, 0.3s
  +00:00.3 - file.write_text {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n-… held as petition p-91a1c279891ee9881eca07be2aa51c11
  +00:00.3 < gemma/local-worker: not applicable (stateless HTTP backend)
  +00:00.3 . returned
* RESULT
{
  "petition": "p-91a1c279891ee9881eca07be2aa51c11",
  "priority": "urgent"
}
* ELEGY AT REST (returned) · 00:00 · 1 requests · 114 tokens
  release    gemma/local-worker: not applicable (stateless HTTP backend)
  Exact outgoing payloads: add `returning json` (`--json`).

$ summonr receipt s-392740916bff382236af4dec8af3899f
* EPITAPH · morning-brief v1 · returned
  run        s-392740916bff382236af4dec8af3899f   by the owner
  chain      #1   after 0000 0000 0000 0000
  contents   inputs, result and 6 event(s); 0 child run(s) — fingerprints only
  signed by  11cd e453 4ac8 9870   ✓ verifies

$ summonr verify
✓ 6 epitaph(s) verify

$ summonr chain mark
summonr-mark:v1:6:122a658cee1a4f591b50b541fa33d73c929e4994314a7b0a1da524ec85a7c08b  2026-12-05T21:24Z
  Paste this anywhere other people can see it: an email, a chat, a notebook.

$ summonr identity
* IDENTITY · this core
  key        ed25519:KgGhKyvnsb2Qwj700DUVAjLRMJZKeBDkKf--917Rwi4
  fingerprint 0914 6a8f bed3 8ab3 38e3 32b3 4e32 6a22 e22f a215 1f77 751b b37f 7c6b 0b9b 2b09

$ summonr receipt export 1 2 chain-export.json
wrote 2 epitaph(s) to chain-export.json

# Verify on another machine using this core's public key:
$ summonr verify chain-export.json --key ed25519:KgGhKyvnsb2Qwj700DUVAjLRMJZKeBDkKf--917Rwi4
✓ the exported chain verifies through #2
```

### See tampering fail (exit `15`)

Modify one field in the exported receipt and re-verify—Summonr rejects it immediately with exit code `15`:

```console
$ sed 's/returned/abstained/' chain-export.json > tampered.json
$ summonr verify tampered.json --key ed25519:KgGhKyvnsb2Qwj700DUVAjLRMJZKeBDkKf--917Rwi4
summonr: epitaph 1: body does not match its link
$ echo $?
15
```

## You do this yourself

Run `summonr verify` yourself if you want independent confirmation of the chain, and copy the `summonr chain mark` line outside the database (an email, chat, or notebook) if you need to detect whole-database rollback or tail truncation later.

## Checkpoint

Verify that `summonr receipt <RUN>` shows `✓ verifies`, `chain-export.json` verifies on another machine given this core's public key (`summonr identity` + `summonr verify chain-export.json --key ed25519:KEY`), and `tampered.json` fails with exit `15`.

Next, test your ritual offline with drills, cassettes, and drift assays in [Chapter 8: Testing](08-testing.md).
