# By example

Short, complete rituals drawn from the tested `examples/` folder in the repository. Run any of them in a temporary `SUMMONR_HOME`:

```bash
export SUMMONR_HOME="$(mktemp -d)"
```

## Cookbook

1. [An AI on-call engineer your security team can approve](on-call.md) — allowlisted `cmd` operations, deterministic error/restart counts, schema-bound model decision, digest-bound held rollback (stale check exit `5`), and signed receipts
2. [Check a service manifest](check-manifest.md) — pure `data.parse_json` + schema validation (`mana.requests: 0`)
3. [Read a receipt, add in code](receipt-total.md) — model extracts integer cents, `data.sum_integers` + `data.assert` verify the subtotal
4. [Route a contact form](route-form.md) — deterministic first; call a model only when category is `"other"`
5. [Redact a document](redact-document.md) — scoped `--under` grants, `user_only` hold input, and post-write `file.stat` read-back check
