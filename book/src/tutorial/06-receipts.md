# 6. Receipts and records

Every **summon** (run) leaves two kinds of records in the local **core** (daemon):

- An **elegy** (`summonr record RUN`) and **ledger** (`summonr logs RUN`): the full local record of inputs, model payloads, token usage, petitions, and chronological events.
- An **epitaph** (`summonr receipt RUN`): a compact, fingerprint-only summary signed with the core's Ed25519 key and linked into a hash chain, so another party can verify what ran without receiving your private prompts or file contents.

## Which outcomes get a receipt

Every run that starts commits an epitaph and a `summon.finished` audit-log row in the same SQLite transaction—regardless of outcome: `returned`, `abstained`, `exhausted`, `failed`, `invalid`, `cancelled`, `unverified`, `interrupted`, and `drifted`. Petition decisions (`permit`, `deny`, `stale`, `failed`, `unverified`) also append their own sealed entries to the chain.

Requests refused *before* a run starts (syntax errors, invalid inputs, missing grants, or unauthorized calls) do not start a summon and do not create a run epitaph; authentication and RBAC refusals are recorded in the audit log.

## Read the elegy and ledger

Using the run ID from Chapter 5 (`s-392740916bff382236af4dec8af3899f`), run `summonr record` *(output below from the Gemma 4 26B run in Chapter 5)*:

```console
$ summonr record s-392740916bff382236af4dec8af3899f
* INCIPIT · VAo s-392740916bff382236af4dec8af3899f
  ritual     morning-brief · version 1 · cf3e204eb5aa2e073c29df35ce8c01bf03490c269677ba46159c4f68ebbf8bb2
  model      gemma/local-worker
  inputs     {"note":"Production database root partition is at 96% and backups just failed."}
  essence    {"requests":1,"time":"60s","tokens":2000,"tool_calls":4}
  petition   p-91a1c279891ee9881eca07be2aa51c11 file.write_text {"path":"brief.md","root":"/tmp/briefs","text":"# Morning brief\n\n- Priority: urgent (Critical infrastructure risk: imminent risk of database outage due to disk space exhaustion combined with a failure in the recovery mechanism (backups).)\n"} (applied)
* LEDGER
  +00:00.0 > morning-brief version 1 invoked
  +00:00.0 - classify: inference admitted · generation cap 2000 (essence)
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
```

To print only the chronological event stream, run `summonr logs s-392740916bff382236af4dec8af3899f`.

## Inspect, verify, and export the epitaph chain

Print a run's signed epitaph and verify the entire local chain:

```console
$ summonr receipt s-392740916bff382236af4dec8af3899f
* EPITAPH · morning-brief v1 · returned
  run        s-392740916bff382236af4dec8af3899f   by the owner
  chain      #1   after 0000 0000 0000 0000
  contents   inputs, result and 6 event(s); 0 child run(s) — fingerprints only
  signed by  11cd e453 4ac8 9870   ✓ verifies

$ summonr verify
✓ 6 epitaph(s) verify
```

To share a verifiable slice of the chain (or anchor the chain head outside your database so whole-database rollback or tail truncation can be detected):

```console
$ summonr chain mark
summonr-mark:v1:6:122a658cee1a4f591b50b541fa33d73c929e4994314a7b0a1da524ec85a7c08b  2026-12-05T21:24Z
  Paste this anywhere other people can see it: an email, a chat, a notebook.

$ summonr receipt export 1 2 chain-export.json
wrote 2 epitaph(s) to chain-export.json

$ summonr verify chain-export.json
✓ the exported chain verifies through #2
```

If any exported receipt or local chain link fails signature or hash verification, `summonr verify` exits with code `15`.

Next, test your ritual offline with cassettes, strict replay, and drift assays in [Chapter 7: Testing](07-testing.md).

---

*Replaces the introductory walkthroughs in `concepts/evidence.md` and `concepts/epitaphs.md`.*
