# Expressions

Expressions appear in `if:`, `match:`, `abstain_if:`, `- assert:`, and `data.filter` predicates. They are written without `${ }`.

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

Precedence from loosest to tightest: `or`, `and`, `not`, then comparisons and membership (`==`, `!=`, `<`, `<=`, `>`, `>=`, `in`, `not in`), then `+`. Use `( ... )` for grouping.

| Syntax | Meaning |
| --- | --- |
| `"text"`, `'text'` | String literals. |
| `42`, `-2`, `0.5`, `1e3` | Number literals; integers keep exact integer representation. |
| `true`, `false`, `null` | Boolean and null literals. |
| `[]`, `["a", "b"]`, `[item.x, 1]` | List literals (see [Lists](#lists)). |
| `x in list`, `x not in list`, `x in text` | Membership or substring (see [`in`](#in)). |
| `a + b` | String concatenation (see [`+`](#joining-strings-with-)). |
| `a == b`, `a != b` | Equality. Integers and decimals compare numerically with exact precision (no lossy cast beyond 2^53). Incompatible known types are a compile error; when static type is unknown (`any`), mismatched runtime types return `false` and emit a compile warning. |
| `a < b`, `a <= b`, `a > b`, `a >= b` | Ordering of two numbers (integers and decimals compare numerically, exactly) or two strings. Strings never compare with numbers. |
| `a and b`, `a or b`, `not a` | Boolean logic; operands must be booleans. `and` and `or` short-circuit. |

Arithmetic is **not** an expression operator; use the pure `data.arithmetic` operation. `inputs.n + 1` is a compile error that says so.

## Lists

```yaml
- if: steps.stale != []
```

`[ ... ]` builds a list from any expressions: `[]`, `["bug", "bypass"]`, `[item.path, 1]`. A list compares equal to another list with equal elements in the same order, so `steps.stale != []` asks whether a list has anything in it. Its static type is a list of the elements' common type (`list of string` for `["a", "b"]`), or a list of any when they differ.

## `in`

```yaml
predicate: item.kind in ["bug", "bypass"]
```

`x in LIST` is `true` when some element equals `x`, by the same rule as `==` (integers and decimals compare numerically). `x in TEXT` is a substring test, and both sides must be strings. Anything else on the right is an error: at compile time when the type is known, at run time otherwise. `x not in LIST` is `not (x in LIST)`, with the same rules. Both bind like a comparison.

## Joining strings with `+`

```yaml
predicate: '"|" + item + "|" in params.files'
```

`+` joins two strings, left to right, and binds tighter than comparisons and `in`. Both sides must be strings; there is no implicit conversion, and on numbers the error points to `data.arithmetic`. A joined string is capped by `limits.data_bytes`, like `data.join`.

## `count`

```yaml
- if: count(steps.stale) > 0
```

`count(x)` is the number of elements in a list, keys in an object, or Unicode scalar values in a string, exactly like `data.count`. It returns an integer; anything else is an error.

## Quantifiers (`all` and `any`)

```yaml
- if: all(f in steps.files: f.bytes < 8000)
- if: any(p in steps.stale: starts_with(p.path, "/srv"))
```

`all(var in list: condition)` is `true` when `condition` is `true` for every element of `list` (and `true` for an empty list). `any(var in list: condition)` is `true` when `condition` is `true` for at least one element (and `false` for an empty list). Both short-circuit on the first decisive element.

- `list` must evaluate to a list, and `condition` must evaluate to a boolean.
- `var` binds the current element inside `condition` and cannot be a reserved name (`inputs`, `steps`, `output`, `true`, `false`, `null`, `and`, `or`, `not`, `in`).
- Quantifiers may nest at most **3 levels deep**, and a single expression evaluation is capped at **10,000 quantifier iterations**.

## String helpers

Six pure string functions are available in expressions:

| Function | Result |
| --- | --- |
| `lower(s)` | Unicode lowercase of `s`. |
| `upper(s)` | Unicode uppercase of `s`. |
| `trim(s)` | `s` with leading and trailing Unicode whitespace removed. |
| `contains(haystack, needle)` | `true` if `needle` occurs in `haystack`. For a list, write `needle in list`. |
| `starts_with(s, prefix)` | `true` if `s` starts with `prefix`. |
| `ends_with(s, suffix)` | `true` if `s` ends with `suffix`. |

Every argument must be a string; numbers, booleans, lists, objects, and `null` are errors (never implicitly converted). Calls may nest (`starts_with(trim(item), "//")`).

## Unknown

A reference to output that an abstention [withheld](outcomes.md#what-an-abstention-withholds) makes the comparison or call it sits in `unknown`. Conditions then follow Strong Kleene logic, so a decided operand still settles the result:

| Expression | Result |
| --- | --- |
| any comparison, `in`, `+`, list or function call with a withheld operand | `unknown` |
| `not unknown` | `unknown` |
| `false and unknown`, `unknown and false` | `false` |
| `true and unknown` | `unknown` |
| `true or unknown`, `unknown or true` | `true` |
| `false or unknown` | `unknown` |

`x in list` with a withheld element is `unknown` even when another element matches.

| Where | On `unknown` |
| --- | --- |
| `if:` with an `unknown:` branch | runs that branch |
| `if:` without one | the frame stops; `compile` refuses it |
| `abstain_if:` | abstains |
| `- assert:` | the assertion does not pass: the frame ends `invalid` |

Two functions take a condition and give a plain boolean:

| Function | Result |
| --- | --- |
| `is_unknown(c)` | `true` when `c` is `unknown`. |
| `if_unknown(c, fallback)` | `c` when it is decided, else `fallback`. |

They are conveniences, not a way around approval: a write in a branch chosen through them still depends on the abstention and is held. `unknown` exists only in conditions. It has no JSON form, and a template (`${...}`) or a `data.*` predicate that reads withheld output is a withheld read, not an `unknown`.

## Limits

Expressions are capped at **4,096 bytes** and **256 tokens**, which also bounds how deeply lists and calls can nest. Quantifiers (`all`/`any`) may nest at most **3 levels deep** and run at most **10,000 iterations** per evaluation. Text built with `+` and lists built with `[...]` are capped by `limits.data_bytes` (default 1 MiB).

Next: [Templates](templates.md) · [The `data` standard library](data.md).
