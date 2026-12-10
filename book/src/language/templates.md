# Templates

> *The trouble with having an open mind, of course, is that people will insist on coming along and trying to put things in it.*
>
> — Terry Pratchett, *Diggers*

String values in `arguments`, `prompt`, `return`, and `requires` scopes support `${ref}` templates. Templates contain only dotted references (no operators or function calls); `${inputs.count + 1}` is a compile error. Escape a literal `${` as `$${`.

## Single reference vs. mixed template

Summonr distinguishes two forms:

1. **Single reference (`"${ref}"`)** — when a string is *only* one `${ref}` (ignoring surrounding whitespace), it evaluates to the referenced value **with its original JSON type** (`integer`, `decimal`, `boolean`, `null`, `array`, or `object`).
   ```yaml
   values: "${steps.lines.output}"   # passes the list itself
   newest: "${inputs.count}"         # passes the integer
   ```
2. **Mixed template (`"prefix ${ref} suffix"`)** — when literal text and one or more `${ref}` appear together, each reference is formatted as text and concatenated into a `string`.

Mixed templates already concatenate in arguments; `+` is for [expressions](expressions.md#joining-strings-with-), where there are no templates.

## No silent stringification in mixed templates

In a mixed template, every `${ref}` must resolve to a **scalar**: `string`, `integer`, `decimal`, or `boolean`.

- Interpolating **`null`**, an **object**, or an **array** into a mixed template is an **error**—at **compile time** when the static type is known to be `null`, `object`, or `list`, and at **run time** otherwise.
- The error names the reference and the explicit fix:
  - For a nullable value, provide a default with `data.get` (or `data.coalesce`) before interpolating.
  - To embed an object or array as JSON text, serialize it explicitly with `data.canonical_json` (or join a list of strings with `data.join`).

Example:

```yaml
- id: payload_json
  operation: data.canonical_json
  arguments: {value: "${steps.items.output}"}
- id: ask
  model:
    prompt: "Review these items: ${steps.payload_json.output}"
```

## Path resolution in templates

Templates use the same path rules as [Expressions](expressions.md): `steps.ID` expands to `steps.ID.output`, reading into `null` is an error except on a skipped step's output, and missing object keys or out-of-range indices are errors.
