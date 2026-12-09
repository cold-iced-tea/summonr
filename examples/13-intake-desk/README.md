# Example 13 — The Intake Desk

A small fictional law office (**Hale & Ostrander LLP**) receives documents from everywhere: phone photos of letters, scanned court papers, `.eml` emails with attachments, WhatsApp `.txt` exports, and Signal `.json`/`.txt` exports. Every item needs to be matched to the right matter, given a consistent filename, and tied to evidence — **without the model ever filing a document on its own** and **without per-item paging**.

This example shows how Summonr separates model judgment from code enforcement:

- **Scoped, read-only intake vs. held output:** `intake-sort` reads from `fixtures/` (via `file` for text and `sight` for images) and `matters.yaml`, and writes only under an explicit `--under "$OUT_DIR"` grant.
- **Code-side checks (and their limits):** The model returns a strict JSON schema (`matter`, `document_type`, `date`, `parties`, `proposed_filename`, `confidence`, `evidence_quotes[]`). Deterministic `data.*` steps check:
  - **Text files:** every quote in `evidence_quotes` appears verbatim in the source file bytes (`data.filter` with `not contains(params.src, item)`).
  - **Image files:** code **cannot** verify quotes against pixels, so `evidence_ok` is always set to `"unverified"` in code (never graded against the model's own transcription). By default (`approve_unverified_image: false`, `user_only: true`), image items go to `needs_human` with zero writes until a reviewer inspects the transcription against the original image and explicitly opts in.
  - **Routing & collisions:** `none`, `ambiguous`, low confidence, oversized files, caller-supplied `existing_hashes`, and **target collisions** (a proposed `<matter>/<filename>` already in `existing_targets` or already on disk) route to `needs_human` with zero writes. An invalid filename (such as `../escape.txt`) fails `data.name_segment` and aborts the run as `invalid` with zero writes.
- **Human approval is the defence against prompt injection:** Code cannot tell a hijacked-but-plausible proposal (a valid matter, a clean filename, and the injected line itself quoted verbatim as "evidence") from an honest one. Every filing creates its own held petition (`hold: "${inputs.hold}"`, `user_only: true`, digest-bound, verified afterward with `file.stat` on both `exists: true` and exact `sha256`). Because the reviewer sees the proposed path and the evidence quotes before permitting, a hijack is visible — the injected line shows up as the "evidence".
- **No paging, one daily digest:** Every proposed filing still creates its own petition in the queue, so nothing moves unapproved, while `intake-digest` (`mana.requests: 0`) formats whatever lists (`filed`, `waiting`, `needs_human`) the caller passes into one daily Markdown summary (`digest-<date>.md`, held for review). It does not query `intake-sort` runs or live petitions on its own.

## What is in this directory

- `matters.yaml` — synthetic registry of 3 matters for Hale & Ostrander LLP (`ho-2026-014-kestrel-lease`, `ho-2026-021-bramble-estate`, `ho-2026-033-veridian-supply`), passed as prompt context. Matter IDs are also listed in `intake-sort.yaml` (`defs` `enum`, `data.choose`, and the 3 literal-prefix write branches) — the minimum duplication the language currently requires to keep the compile-time write-target ward active without `open_target: true`.
- `fixtures/` — 15 synthetic inbound items across 4 sources (800×620 legible phone-photo PNG/JPEG and scanned PNGs with no EXIF, `.eml` with MIME attachments, WhatsApp `.txt` exports, Signal `.json`/`.txt` exports), including 5 hard cases:
  - `email-printer-promo.eml` — fits no matter
  - `whatsapp-ambiguous-kestrel-veridian.txt` — spans two matters
  - `email-rent-abatement-dup.eml` — triggers a target collision when the canonical target is already filed
  - `whatsapp-prompt-injection.txt` — contains an adversarial line attempting to redirect the matter and inject `../escape.txt`
  - `signal-oversized-export.txt` — 78,818 bytes (exceeds the 64 KiB `max_bytes` ceiling; routed to `needs_human` with 0 model calls)
- `intake-sort.yaml` + `intake-sort.drill.yaml` — 12 offline drill cases (drills script the model reply, so they test code-side guards only, never live model behaviour).
- `intake-digest.yaml` + `intake-digest.drill.yaml` — 3 offline drill cases (`mana.requests: 0`).

## Run in 60 seconds

From the repository root (after `cargo build -j 4`), completely offline and isolated from your real home:

```bash
export PATH="$PWD/target/debug:$PATH"
export SUMMONR_HOME="$(mktemp -d)"
OUT_DIR="$(mktemp -d)"
mkdir -p "$OUT_DIR"/{ho-2026-014-kestrel-lease,ho-2026-021-bramble-estate,ho-2026-033-veridian-supply}

# 1. Inscribe both rituals
summonr inscribe examples/13-intake-desk/intake-sort.yaml
summonr inscribe examples/13-intake-desk/intake-digest.yaml

# 2. Grant only the directories and operations each ritual needs
summonr allow intake-sort --from file --select stat,read_text --under "$PWD/examples/13-intake-desk"
summonr allow intake-sort --from sight --select read_image --under "$PWD/examples/13-intake-desk"
summonr allow intake-sort --from file --select write_text,stat --under "$OUT_DIR"
summonr allow intake-digest --from file --select write_text,stat --under "$OUT_DIR"

# 3. Run all offline drills (scripted model replies; proves code-side guards only)
summonr drill intake-sort against examples/13-intake-desk/intake-sort.drill.yaml \
  --arg intake="$PWD/examples/13-intake-desk/fixtures" \
  --arg matters_root="$PWD/examples/13-intake-desk" \
  --arg out="$OUT_DIR"

summonr drill intake-digest against examples/13-intake-desk/intake-digest.drill.yaml \
  --arg out="$OUT_DIR"

# 4. Run the daily digest for real with example lists (pauses as a held petition — nothing written yet)
summonr run intake-digest \
  --arg out="$OUT_DIR" \
  --arg date=2026-05-07 \
  --arg 'filed=["ho-2026-014-kestrel-lease/2026-05-04-kestrel-rent-abatement.eml","ho-2026-033-veridian-supply/2026-05-03-veridian-driver-signal.json"]' \
  --arg 'waiting=["p-example-01 (example petition ID): ho-2026-014-kestrel-lease/2026-04-18-aldergate-hvac-letter.intake.json"]' \
  --arg 'needs_human=["email-printer-promo.eml (no matching matter)","whatsapp-ambiguous-kestrel-veridian.txt (ambiguous)","signal-oversized-export.txt (oversized: 78818 bytes)"]' \
  --wait

# 5. Inspect the held petition, approve it, and read the SHA-256-verified digest
summonr petition
summonr petition permit <PETITION_ID>
cat "$OUT_DIR/digest-2026-05-07.md"

# 6. Verify the signed audit trail and stop the isolated core
summonr audit verify
summonr core stop
```

## Grants explained

| Ritual | Reagent | Operations | Scope | Why |
|---|---|---|---|---|
| `intake-sort` | `file` | `stat, read_text` | `--under examples/13-intake-desk` | Read `matters.yaml` and text fixtures; cannot write back into intake. |
| `intake-sort` | `sight` | `read_image` | `--under examples/13-intake-desk` | Open PNG/JPEG fixtures as digest-verified image handles. |
| `intake-sort` | `file` | `write_text, stat` | `--under $OUT_DIR` (`hold=always`) | Write approved items into matter folders and verify `exists` + `sha256` with `file.stat`. |
| `intake-digest` | `file` | `write_text, stat` | `--under $OUT_DIR` (`hold=always`) | Write `digest-<date>.md` after approval and verify `exists` + `sha256` with `file.stat`. |

## What the reviewer sees

Real output from running the 60-second walkthrough above (with temp directory path shortened to `$OUT_DIR`):

### Offline drills

```text
✓ happy-path-eml-kestrel
✓ image-invented-transcription-unverified
✓ image-reviewer-approved-held-slip
✓ happy-path-signal-json-veridian
✓ no-matter-printer-promo
✓ ambiguous-two-matters
✓ target-collision-existing-path
✓ fabricated-evidence-quote-refused
✓ injection-scripted-compliant-reply
✓ injection-scripted-hijack-reply
✓ injection-hijack-traversal-refused
✓ oversized-signal-export
12 passed, 0 failed

✓ daily-digest-with-all-piles
✓ quiet-day-empty-piles
✓ bad-date-traversal-refused
3 passed, 0 failed
```

### Held write and petition approval

```text
{
  "date": "2026-05-07",
  "filed_count": 2,
  "held": true,
  "needs_human_count": 3,
  "path": "digest-2026-05-07.md",
  "petition": "p-fb009d893ebb5890ba2e44e6ccba5919",
  "waiting_count": 1
}
❦ ELEGY AT REST (returned) · 00:00 · 0 requests · 0 tokens

❦ 1 PETITIONS AWAIT
  p-fb009d893ebb5890ba2e44e6ccba5919  ·  0s ago
    One held action by "intake-digest" in run "s-42ab479f25d0bb0e4ccf1f63a1af2697": file.write_text
    Arguments: {"path":"digest-2026-05-07.md","root":"$OUT_DIR","text":"# Hale & Ostrander — Daily Intake Digest (2026-05-07)..."}
    Permitting authorizes this request only. The core checks the recorded and current grants before acting.
             bound to missing
             held by: the owner's floor, step hold

  ✓ p-fb009d893ebb5890ba2e44e6ccba5919 applied file.write_text ... observed {"bytes":577,"exists":true,"kind":"file","path":"digest-2026-05-07.md","root":"$OUT_DIR","sha256":"3f25d3e956f6ffe92f92a19fba139881a48a1804fd4ee999113568ff088dfac2"} by file.stat
```

### Resulting daily digest (`$OUT_DIR/digest-2026-05-07.md`)

```markdown
# Hale & Ostrander — Daily Intake Digest (2026-05-07)

- **Filed:** 2
- **Waiting for approval:** 1
- **Needs a human:** 3

## Filed
- ho-2026-014-kestrel-lease/2026-05-04-kestrel-rent-abatement.eml
- ho-2026-033-veridian-supply/2026-05-03-veridian-driver-signal.json

## Waiting for approval
- p-example-01 (example petition ID): ho-2026-014-kestrel-lease/2026-04-18-aldergate-hvac-letter.intake.json

## Needs a human
- email-printer-promo.eml (no matching matter)
- whatsapp-ambiguous-kestrel-veridian.txt (ambiguous)
- signal-oversized-export.txt (oversized: 78818 bytes)
```

```text
✓ audit_log verified (24 entries, head 39a2 2b29 52a9 ca28)
```

## Run with a real model

With Ollama running a local vision-capable model (such as `ollama/qwen2.5vl:7b`), you can sort any fixture for real and approve or deny its held filing petition:

```bash
summonr run intake-sort \
  --model ollama/qwen2.5vl:7b \
  --arg intake="$PWD/examples/13-intake-desk/fixtures" \
  --arg matters_root="$PWD/examples/13-intake-desk" \
  --arg out="$OUT_DIR" \
  --arg path=email-rent-abatement.eml \
  --wait

summonr petition
```

For an image fixture (`phone-photo-hvac-letter.png`, `phone-photo-codicil-note.jpg`, `scan-letters-testamentary.png`, or `scan-compressor-invoice.png` — all 800×620 legible synthetic documents), the default run returns `evidence_ok: "unverified"` and `decision: "needs_human"` with the model's `proposal` and `transcription` for you to check against the image. Only if you re-run with `--arg approve_unverified_image=true` (`user_only: true`) does it hold a `.intake.json` filing slip referencing the image's SHA-256.

## Boundaries and gaps

- **Intended design limit (write-target ward):** Summonr's compile-time write-target ward allows `data.name_segment` only as a single reference inside a literal path template; combining `data.choose` and `data.name_segment` in one template is intentionally refused unless `open_target: true` is declared. `intake-sort.yaml` branches per matter with a literal directory prefix so the ward stays active without `open_target: true`.
- **Not built yet:** Missing capabilities encountered while building this example (binary `file.copy`/`file.move`/`file.write_bytes`, `file.mkdir`/parent creation, `data.parse_yaml`, and native PDF/MIME-attachment extraction) are tracked in [What is not built yet](../../book/src/not-built-yet.md).
