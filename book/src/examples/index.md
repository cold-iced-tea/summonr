# By example

> *The work of the eyes is done. Go now and do the heart-work on the images imprisoned within you.*
>
> — Rainer Maria Rilke, “Turning-point”

Short, complete rituals drawn from the tested `examples/` folder in the repository. Run any of them in a temporary `SUMMONR_HOME`:

```bash
export SUMMONR_HOME="$(mktemp -d)"
```

## Cookbook

1. [An AI on-call engineer your security team can approve](on-call.md) — allowlisted `cmd` operations, deterministic error/restart counts, schema-bound model decision, digest-bound held rollback (stale check exit `5`), and signed receipts
2. [TAT-QA: let code do the arithmetic](tatqa.md) — model picks cells and writes an expression; code checks grounding and computes the answer (78.0% vs 57.3% CoT on 300 test questions; bundled offline replay in `summonr demo`)
3. [Check a service manifest](check-manifest.md) — pure `data.parse_json` + schema validation (`mana.requests: 0`)
4. [Read a receipt, add in code](receipt-total.md) — model extracts integer cents, `data.sum_integers` + `data.assert` verify the subtotal
5. [Route a contact form](route-form.md) — deterministic first; call a model only when category is `"other"`
6. [Redact a document](redact-document.md) — scoped `--under` grants, `user_only` hold input, and post-write `file.stat` read-back check
7. [The intake desk](intake-desk.md) — text + `sight` vision intake sorting, code-verified text quotes, unverified-image gate, held SHA-256-verified filings, and a zero-inference daily digest
