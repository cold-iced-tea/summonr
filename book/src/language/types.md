# Types

Summonr checks types statically at `compile` / `inscribe` time and enforces schemas at run time. Unknown fields, mismatched types, and invalid operations are compile errors rather than runtime guesses.

## Input types

Each entry under `inputs:` declares a `type` (or uses the compact form `name: string`):

| Declared type | Static type | Notes |
| --- | --- | --- |
| `string` | `string` | UTF-8 text. |
| `integer` | `integer` | Exact 64-bit signed integer; supports `min` and `max`. |
| `decimal` (alias `number`) | `decimal` | Finite floating-point number; integer inputs coerce cleanly when passed to a `decimal` input. Supports `min` and `max`. |
| `boolean` | `boolean` | `true` or `false`. |
| `list` (alias `array`) | `list` (or `list of T` when `schema` is given) | JSON array; supply `schema` to type elements statically. |
| `object` | `any` (or closed/open `object` when `schema` is given) | JSON object; supply `schema` to type fields statically. |

Inputs may also set `default` (validated against the declared type) and `user_only: true` (refuses overrides from non-owner callers such as MCP familiars).

## Static type inference

The compiler tracks nine internal types across expressions, templates, step outputs, loop variables, child ritual returns, and `return:`:

| Type | Meaning |
| --- | --- |
| `string`, `integer`, `decimal`, `boolean`, `null` | Scalar types. |
| `list of T` | Homogeneous list whose elements have static type `T`. |
| `object` | Object with known field types (closed when `additionalProperties: false`). |
| `nullable T` | Value that may be `T` or `null` (for example, a step defined inside an `if` branch, or a `[T, "null"]` schema). |
| `any` | Dynamically typed value (for example, `data.parse_json` without a `schema`, or an unschematized `object` input). |

## What the type checker enforces

- **Conditions (`if`, `abstain_if`, `data.filter` predicate):** must evaluate to `boolean`. Passing a number or string is a compile error.
- **Ordering (`<`, `<=`, `>`, `>=`):** requires two numbers (`integer`/`decimal`) or two `string`s; comparing a string with a number is a compile error.
- **Equality (`==`, `!=`):** incompatible known types (for example `integer == string`) are a compile error. When either non-null side has type `any`, compile succeeds with a **warning** (mismatched runtime types evaluate to `false`).
- **String helpers (`lower`, `upper`, `trim`, `contains`, `starts_with`, `ends_with`):** every argument must be `string`.
- **Mixed templates:** interpolating a statically known `null`, `object`, or `list` into a mixed text template is a compile error. See [Templates](templates.md).
- **Tool arguments, child ritual arguments, and `output_schema`:** checked against declared tool/child/return types before anything runs.

---

*Replaces type-checking sections of `concepts/rituals.md` and `reference/ritual-format.md`.*
