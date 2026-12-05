# Expressions

Expressions appear in `if:`, `abstain_if:`, `- assert:`, and `data.filter` predicates. They are written without `${ }`.

## References

| Prefix | Meaning |
| --- | --- |
| `inputs.NAME` | A resolved input. |
| `steps.ID` | Shorthand for `steps.ID.output` (`steps.ID.FIELD` also expands to `steps.ID.output.FIELD` except for `output`, `status`, `kind`, `counts`). |
| `steps.ID.output...` | An earlier step's output and fields/indices inside it. |
| `VAR...` | The current loop element inside an `each` (or `item` inside `data.filter`). |
| `output...` | The step's own output (allowed only in `abstain_if`). |

Path segments walk into objects by key and into lists by zero-based index (`steps.select.output.0.id`). Any unknown root or misspelled prefix (such as `input.text`) is a compile error, never guessed.

### Nulls and missing fields

- Reading a field or index **into `null`** is a runtime error naming the path.
- **Exception (skipped steps):** if step `move` was skipped (for example in an untaken `if` branch), `steps.move.output` and `steps.move.output.moved` evaluate to `null` so conditions on skipped steps still work.
- A missing key in an object or an out-of-range list index is a runtime error. Use `data.get` with a `default` when a field may be absent.

## Operators and literals

Precedence from loosest to tightest: `or`, `and`, `not`, then comparisons (`==`, `!=`, `<`, `<=`, `>`, `>=`). Use `( ... )` for grouping.

| Syntax | Meaning |
| --- | --- |
| `"text"`, `'text'` | String literals. |
| `42`, `-2`, `0.5`, `1e3` | Number literals; integers keep exact integer representation. |
| `true`, `false`, `null` | Boolean and null literals. |
| `a == b`, `a != b` | Equality. Integers and decimals compare numerically with exact precision (no lossy cast beyond 2^53). Incompatible known types are a compile error; when static type is unknown (`any`), mismatched runtime types return `false` and emit a compile warning. |
| `a < b`, `a <= b`, `a > b`, `a >= b` | Ordering of two numbers (integers and decimals compare numerically, exactly) or two strings. Strings never compare with numbers. |
| `a and b`, `a or b`, `not a` | Boolean logic; operands must be booleans. `and` and `or` short-circuit. |

Arithmetic is **not** an expression operator; use the pure `data.arithmetic` operation.

## String helpers

Six pure string functions are available in expressions:

| Function | Result |
| --- | --- |
| `lower(s)` | Unicode lowercase of `s`. |
| `upper(s)` | Unicode uppercase of `s`. |
| `trim(s)` | `s` with leading and trailing Unicode whitespace removed. |
| `contains(haystack, needle)` | `true` if `needle` occurs in `haystack`. |
| `starts_with(s, prefix)` | `true` if `s` starts with `prefix`. |
| `ends_with(s, suffix)` | `true` if `s` ends with `suffix`. |

Every argument must be a string; numbers, booleans, lists, objects, and `null` are errors (never implicitly converted). Calls may nest (`starts_with(trim(item), "//")`).

## Limits

Expressions are capped at **4,096 bytes** and **256 tokens**.

Next: [Templates](templates.md) · [The `data` standard library](data.md).

---

*Replaces `reference/expressions.md`.*
