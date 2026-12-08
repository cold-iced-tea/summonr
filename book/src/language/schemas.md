# Schemas

> *The trouble with writing fiction is that it has to make sense, whereas real life doesn't.*
>
> — Iain M. Banks

Summonr uses a strict, closed subset of JSON Schema to validate:

- `model.schema` (a model step's required JSON output shape)
- `output_schema` (a ritual's return shape, checked statically and at run time)
- `inputs.<name>.schema` (structured `object` and `list` inputs)
- `data.parse_json` `schema` (validated JSON parsing)

Unsupported JSON Schema keywords (such as `oneOf`, `anyOf`, `patternProperties`, or remote `$ref` URLs) are rejected at compile time rather than silently ignored.

## Supported JSON Schema keywords

| Keyword | Applies to | Meaning |
| --- | --- | --- |
| `type` | any | Single type (`"string"`, `"integer"`, `"number"`, `"boolean"`, `"array"`, `"object"`, `"null"`) or nullable pair `[T, "null"]` / `["null", T]`. |
| `enum` | scalar | Closed list of allowed literal values. |
| `properties` | `object` | Map of field names to subschemas. |
| `required` | `object` | List of required field names. |
| `additionalProperties` | `object` | Boolean (`false` forbids undeclared fields). |
| `items` | `array` | Element subschema. |
| `minItems`, `maxItems` | `array` | Array length bounds. |
| `minLength`, `maxLength` | `string` | String length bounds. |
| `minimum`, `maximum` | `integer`, `number` | Inclusive numeric bounds. |
| `$defs` / `defs` and `$ref` | any | Local schema reuse via `{"$ref": "#/$defs/<name>"}`; validated for cycles and inlined at prepare time. |

## Compact shorthands

Anywhere Summonr accepts a schema (`output_schema`, `model.schema`, `inputs.*.schema`, `data.parse_json` `schema`), you may write compact forms that normalize to standard JSON Schema before hashing and validation:

- **Scalar names:** `string`, `integer`, `number`, `boolean`, `null`
- **Typed lists:** `array<string>`, `list<integer>`
- **Nullable pairs:** `[string, "null"]`, `["null", integer]`
- **Enum arrays:** `[Receipts, Action, abstain]`
- **Closed object maps:** `{folder: [Receipts, Action], note?: string}` (fields without `?` are `required`, and `additionalProperties: false` is set automatically)

## Reusable definitions (`defs` / `$defs`)

Declare shared subschemas at the top level of a ritual under `defs:` (or `$defs:`) or inside a schema's `$defs:`, and reference them with `{"$ref": "#/$defs/<name>"}`. Recursive or cyclic `$ref` chains are refused at compile time.

## Keeping property order (`schema_order` / `inscribed_order`)

By default, Summonr sorts JSON object keys alphabetically when canonicalizing a ritual so its content hash is independent of formatting. For constrained-decoding backends such as Ollama, however, object fields are emitted in schema property order—so listing `reason` before `category` lets the model explain before deciding.

Set `schema_order: true` (or its themed alias `inscribed_order: true`) on a `model` step to keep the property order as written across the root schema, nested objects, array item objects, and inlined `$defs`/`$ref`:

```yaml
- id: decide
  model:
    instructions: "Explain your reasoning before choosing a category."
    prompt: "${inputs.text}"
    schema_order: true
    schema:
      reason: string
      category: [Receipts, Action, abstain]
```

- **Hash stability:** rituals that omit `schema_order` (or set `schema_order: false`) hash identically to before.
- **Order bound in hash:** when `schema_order: true` is set, the canonical definition stores a `schema_order` map (keyed by JSON Pointer to each object schema), so two rituals differing only in kept property order produce different content hashes.
- **Wire preservation & inspection:** Ollama (`format`), OpenAI-compatible (`response_format`), prompt-mode schemas, and `kind: command` prompts receive properties in the kept order, and `compile` / `compile_ritual` and drills report `schema_orders`.

Next: [Outcomes and exit codes](outcomes.md) · [Assays and drift](../schools/alchemy/assays.md).
