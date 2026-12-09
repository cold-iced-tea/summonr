# The intake desk

Source: `examples/13-intake-desk/`. A small law office (*Hale & Ostrander LLP*, fictional) sorts inbound documents from four sources — legible synthetic phone photos, scanned images, `.eml` emails with attachments, and WhatsApp/Signal chat exports — into matter folders with human approval on every move and one daily digest instead of per-item paging.

## What it demonstrates

- **Text and vision in one ritual (`intake-sort.yaml`):** Reads text files with `file.read_text` and PNG/JPEG images with `sight.read_image`, asks a model for a strict JSON proposal (`matter`, `document_type`, `date`, `parties`, `proposed_filename`, `confidence`, `evidence_quotes[]`), and runs deterministic `data.*` checks before any write.
- **Code-verified text evidence, unverified image evidence:** On text files, `data.filter` checks that every quote in `evidence_quotes` appears verbatim in the real file bytes. On image files, code cannot check quotes against pixels, so `evidence_ok` is always set to `"unverified"` in code (never graded against the model's own transcription) and images route to `needs_human` with zero writes unless the owner explicitly passes `approve_unverified_image: true` (`user_only: true`) after reviewing the transcription.
- **Fail-closed routing vs. invalid filenames:** `none`, `ambiguous`, low confidence, oversized files, hash collisions, and target collisions (an already-filed `<matter>/<filename>`) route to `needs_human` with zero writes. A bad filename such as `../escape.txt` fails `data.name_segment` and aborts the run as `invalid` with zero writes.
- **Owner approval as the prompt-injection defence:** Code cannot distinguish a hijacked-but-plausible proposal (valid matter, clean filename, injected line itself quoted verbatim as "evidence") from an honest one. Every filing creates its own held petition (`hold: "${inputs.hold}"`, `user_only: true`, digest-bound, verified afterward with `file.stat` on `exists: true` and `sha256`), showing the proposed target and evidence quotes to the reviewer so a hijack is visible before anything is written.
- **Zero-inference daily digest (`intake-digest.yaml`):** Formats caller-supplied `filed`, `waiting`, and `needs_human` lists into `digest-<date>.md` (`mana.requests: 0`, held for review, verified by `sha256`). It does not query `intake-sort` runs or live petitions itself; "no alert spam" means no per-item paging, just one daily summary alongside the petition queue.

## Run the drills offline

Drills script the model reply, so they prove code-side guards only — never live model behaviour.

```bash
export SUMMONR_HOME="$(mktemp -d)"
OUT="$(mktemp -d)"

summonr inscribe examples/13-intake-desk/intake-sort.yaml
summonr inscribe examples/13-intake-desk/intake-digest.yaml
summonr allow intake-sort --from file --select stat,read_text --under "$PWD/examples/13-intake-desk"
summonr allow intake-sort --from sight --select read_image --under "$PWD/examples/13-intake-desk"
summonr allow intake-sort --from file --select write_text,stat --under "$OUT"
summonr allow intake-digest --from file --select write_text,stat --under "$OUT"

summonr drill intake-sort against examples/13-intake-desk/intake-sort.drill.yaml \
  --arg intake="$PWD/examples/13-intake-desk/fixtures" \
  --arg matters_root="$PWD/examples/13-intake-desk" \
  --arg out="$OUT"

summonr drill intake-digest against examples/13-intake-desk/intake-digest.drill.yaml \
  --arg out="$OUT"

summonr core stop
```

The 15 drill cases cover happy paths across `.eml` and Signal JSON, image items with invented transcriptions (`evidence_ok: "unverified"`, `needs_human`, 0 writes) vs. explicit owner opt-in, no matching matter, ambiguous matter, target collision, fabricated text evidence quote (refused in code), scripted compliant and hijacked replies on a prompt-injection fixture (demonstrating that a plausible hijack is still held for human review while a traversal filename aborts as `invalid`), and an oversized file (0 model calls).

See `examples/13-intake-desk/README.md` for the full 60-second walkthrough, real petition output, and local-model invocation, and [What is not built yet](../not-built-yet.md) for the missing capabilities encountered.

Next: explore [The language](../language/ritual-format.md) or [Abjuration, the study of wards](../schools/abjuration/index.md).
