# Redact a document

Source: `examples/09-redact-document/redact-document.yaml`. Demonstrates input-scoped `--under` grants, a `user_only: true` hold flag that an agent cannot turn off, and a post-write `file.stat` read-back check (`verify:`).

```yaml
language_version: 1
ritual: redact-document
description: Copy one document from an intake directory to an output directory with its account identifiers masked, holding the write for review.
window: {title: Redaction desk, accent: "#9c3d2e"}
inputs:
  intake: {type: string}
  out: {type: string}
  path: {type: string}
  hold: {type: boolean, default: true, user_only: true}
requires:
  - {reagent: file, action: read_text, on: {root: "${inputs.intake}"}}
  - {reagent: file, action: write_text, on: {root: "${inputs.out}"}}
  - {reagent: file, action: stat, on: {root: "${inputs.out}"}}
mana: {requests: 0, time: 1m}
steps:
  - id: read_in
    operation: file.read_text
    arguments: {root: "${inputs.intake}", path: "${inputs.path}"}
  - id: mask_ssn
    operation: data.replace
    arguments: {text: "${steps.read_in.output.text}", from: "123-45-6789", to: "[REDACTED-SSN]"}
  - id: mask_acct
    operation: data.replace
    arguments: {text: "${steps.mask_ssn.output}", from: "ACCT-998811", to: "[REDACTED-ACCT]"}
  - id: write_out
    operation: file.write_text
    hold: "${inputs.hold}"
    arguments: {root: "${inputs.out}", path: "${inputs.path}", text: "${steps.mask_acct.output}"}
    verify:
      observe: file.stat
      arguments: {root: "${inputs.out}", path: "${inputs.path}"}
      expect: {exists: true}
return:
  path: "${inputs.path}"
  held: "${steps.write_out.output.held}"
  petition: "${steps.write_out.output.petition}"
```

```bash
OUT="$(mktemp -d)"
summonr inscribe examples/09-redact-document/redact-document.yaml
summonr allow redact-document --from file --select read_text --under "$PWD/examples/09-redact-document"
summonr allow redact-document --from file --select write_text,stat --under "$OUT"
summonr run redact-document --arg intake="$PWD/examples/09-redact-document/intake" --arg out="$OUT" --arg path=case-4817.txt --wait
summonr petition
```

Next: explore [The language](../language/ritual-format.md) or [Abjuration, the study of wards](../schools/abjuration/index.md).
