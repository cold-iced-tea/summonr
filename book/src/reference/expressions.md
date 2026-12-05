# References and conditions

## References

A reference names a value with a dotted path inside `${ ... }`.

| Starts with | Refers to |
| --- | --- |
| `inputs.NAME` | A resolved input |
| `steps.ID` | Shorthand for `steps.ID.output` (`steps.ID.FIELD` also expands to `steps.ID.output.FIELD` except for `output`, `status`, `kind`, `counts`) |
| `steps.ID.output...` | That step's output, and fields inside it |
| `VAR...` | The current loop element, inside an `each` |

Path segments walk into objects by key and into lists by index: `steps.select.output.0.id`.

Anything else is rejected at validation as ambiguous. `${input.text}` is an error, not a guess at `inputs.text`.

A step can only refer to steps **defined earlier** in its own scope or an enclosing one. Ids inside an `each` body are not visible outside it.

### Typed or textual

- A string that is **exactly one** reference yields the value with its type (including `null`, objects, and lists): `newest: "${inputs.count}"` passes the integer `6`.
- Any other string (mixing text and references) substitutes only **strings, numbers, and booleans**: `"Folder: ${steps.c.output.folder}"`. Interpolating `null`, an object, or a list into a mixed template is an error (at compile time when the static type is known, and at run time otherwise). Use `data.get` with a default for nullable values, or `data.canonical_json` to embed JSON.

### Nulls and missing fields

Reading a field or index into `null`, a missing key in an object, or an out-of-range index is an error at run time. The one exception is a **skipped step's output**: if `move` was skipped, `steps.move.output` and `steps.move.output.moved` evaluate to `null` so conditions on skipped steps still work.

## Conditions

Conditions appear in `if:` and `abstain_if:`. They are written without `${ }`.

```yaml
if: inputs.apply and steps.classify.output.folder != "abstain"
abstain_if: output.folder == "abstain"
```

| Syntax | Meaning |
| --- | --- |
| `a == b`, `a != b` | Equality of two values (mismatched runtime types where static types were unknown evaluate to `false`, with a compile warning) |
| `a < b`, `a <= b`, `a > b`, `a >= b` | Ordering of two numbers (integers and decimals compare numerically) or two strings; no implicit string/number conversion |
| `a and b`, `a or b`, `not a` | Boolean logic; operands must be `true` or `false` |
| `( ... )` | Grouping |
| `"text"`, `'text'` | Strings |
| `42`, `-2`, `0.5`, `1e3` | Numbers; integers retain their exact representation |
| `true`, `false`, `null` | Literals |
| `inputs.x`, `steps.id.output.f`, `item.f` | References |
| `output.f` | The step's own output (only in `abstain_if`) |

| `lower(s)`, `trim(s)`, ... | String helpers; see below |

Precedence, loosest first: `or`, `and`, `not`, then comparison.

### String helpers

Conditions and `data.filter` predicates can call six pure string functions:

| Function | Result |
| --- | --- |
| `lower(s)` | `s` in lower case (Unicode-aware) |
| `upper(s)` | `s` in upper case (Unicode-aware) |
| `trim(s)` | `s` without leading and trailing whitespace |
| `contains(haystack, needle)` | `true` if `needle` occurs in `haystack` |
| `starts_with(s, prefix)` | `true` if `s` begins with `prefix` |
| `ends_with(s, suffix)` | `true` if `s` ends with `suffix` |

Every argument must be a string. A number, boolean, list, object or `null` is an error, never converted: `lower(steps.count.output)` fails if the output is `3`. Validation checks argument types where it knows them, so `contains(inputs.name, inputs.count)` with an integer `count` is rejected before the run. Calls nest, `starts_with(trim(item), "//")`, and they count toward the same 256-token limit as the rest of the expression. An unknown name or the wrong number of arguments is an error when the ritual is checked. These are the only functions; there are no user-defined ones.

```yaml
# Keep the lines that are neither blank nor a `//` comment.
- id: code
  operation: data.filter
  arguments:
    values: "${steps.lines.output}"
    predicate: "trim(item) != '' and not starts_with(trim(item), '//')"
```

Arithmetic is an explicit `data.arithmetic` operation, not an expression operator. Conditions are limited to 4,096 bytes and 256 tokens. A condition must evaluate to a boolean; anything else is an error. `and` and `or` short-circuit: if the left side decides the result, the right side is not evaluated.
