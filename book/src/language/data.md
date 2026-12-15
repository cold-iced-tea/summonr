# The `data` standard library

> *Calculemus! (Let us calculate!)*
>
> — Gottfried Wilhelm Leibniz

`data` is Summonr's built-in pure reagent (51 operations). Every `data.*` operation is deterministic and side-effect-free: no filesystem, network, clock, randomness, or model calls. Pure operations require no **grant**, are never recorded into cassettes, and are computed live during replay. They spend no **mana**: no `tool_calls`, no `items` (also for each value of `data.map`, `data.filter` and `data.fold`), and no declared price. Pure work is bounded only by `mana.time` and the data limits. Values are size-capped (default 1 MiB, owner-configurable from 64 KiB to 16 MiB via `limits.data_bytes` in `config.yaml`) and integer arithmetic is overflow-checked.

## Arithmetic and numeric

| Operation | Effect | Purpose |
| --- | --- | --- |
| `data.arithmetic` | pure | Checked signed 64-bit integer arithmetic (`add`, `subtract`, `multiply`, `divide`, `remainder`). |
| `data.sum_integers` | pure | Sum a list of signed 64-bit integers with checked overflow. |
| `data.abs` | pure | Checked integer absolute value. |
| `data.clamp` | pure | Clamp a signed integer between `min` and `max`. |
| `data.min` | pure | Minimum of a non-empty homogeneous array (numbers or strings; integers and decimals compare numerically). |
| `data.max` | pure | Maximum of a non-empty homogeneous array (numbers or strings; integers and decimals compare numerically). |
| `data.range` | pure | Bounded integer sequence from `start` up to `end` by `step`. |

## Comparison, logic, and assertions

| Operation | Effect | Purpose |
| --- | --- | --- |
| `data.compare` | pure | Explicit comparison (`eq`, `ne`, `lt`, `le`, `gt`, `ge`). Integers and decimals compare numerically; strings never order against numbers. |
| `data.all` | pure | `true` only when every boolean in `values` is `true`. |
| `data.any` | pure | `true` when at least one boolean in `values` is `true`. |
| `data.logic` | pure | Explicit boolean logic (`and`, `or`, `xor`, `not`). |
| `data.select` | pure | Conditional value selection (`condition`, `then`, `else`) without branching steps. |
| `data.switch` | pure | Ordered first-match value selection (`cases: [{when, then}]`, required `else`, optional `unknown`) under Strong Kleene (`K_3`) logic. Inactive arms are not evaluated; if any `when` can evaluate to `unknown`, an explicit `unknown:` arm is required unless collapsed via `is_unknown`/`if_unknown`. All-literal/untainted arms endorse write targets like `data.choose`; abstention marks propagate to downstream writes. |
| `data.arg_grounded` | pure | Compute Dung's unique grounded 3-valued labelling (`in`, `out`, `undecided`, `reinstated`, `labels`, `reason`: `"grounded" \| "attack_cycle"`, `has_cycle`, and optional `target_status` / `target_reinstated`) for an argumentation graph (`arguments: [string]`, `attacks: [{from, to}]`, optional `target`). |
| `data.assert` | pure | Require an explicit boolean `condition`; when `false`, ends the run (or `each` item) with outcome [`invalid`](outcomes.md) (exit `11`) and `message`. |
| `data.coalesce` | pure | First non-null element of `values`, or `null`. |
| `data.value` | pure | Return `value` itself, typed as written: the plain way to build an object or list in a step (`{value: {path: "${inputs.path}", n: 1}}`). Replaces `data.select` with `condition: true` and `data.get` with `path: ""`. |

## JSON, objects, and hashing

| Operation | Effect | Purpose |
| --- | --- | --- |
| `data.parse_json` | pure | Parse exact JSON text and optionally validate against `schema`; no repair. |
| `data.canonical_json` | pure | Canonical sorted-key JSON string of a value (use before embedding objects/arrays into mixed templates). |
| `data.sha256` | pure | SHA-256 hex digest of UTF-8 text. |
| `data.get` | pure | Read a RFC 6901 JSON pointer (`path`) from `value` with optional `default`; missing pointer without `default` errors. |
| `data.keys` | pure | Sorted keys of an object. |
| `data.entries` | pure | Sorted `[key, value]` entries of an object. |
| `data.from_entries` | pure | Build an object from key/value entries; duplicate keys fail. |
| `data.project` | pure | Select named `fields` from an object; missing fields fail. |
| `data.merge` | pure | Merge `left` and `right` objects with an explicit conflict policy. |
| `data.set` | pure | Return an object with one named field added or replaced. |
| `data.omit` | pure | Return an object with named fields removed. |

## Lists and collections

| Operation | Effect | Purpose |
| --- | --- | --- |
| `data.count` | pure | Count array elements, object keys, or Unicode scalar values in a string. |
| `data.concat` | pure | Concatenate `left` and `right` arrays. |
| `data.slice` | pure | Bounded array slice (`start`..`end`); `end` defaults to the list's length. |
| `data.sort` | pure | Stable typed ordering over numbers (integers and decimals together) or strings. |
| `data.unique` | pure | Distinct JSON values preserving first-seen order. |
| `data.unique_by` | pure | First object for each combination of named `fields`. |
| `data.flatten` | pure | Concatenate an array of arrays, one level. |
| `data.index_of` | pure | Index of the first equal element, or with `match: contains` / `match: prefix` the first string containing or starting with `needle`; `null` when absent. |
| `data.map` | pure | Bounded pure transformation applying a `data.*` operation to each element (`${item}`, `${index}`). |
| `data.filter` | pure | Bounded selection keeping elements where `predicate` (an expression over `item`) is `true`. |
| `data.fold` | pure | Bounded pure reduction over `values` starting from `initial` (`${acc}`, `${item}`). |

## Strings

| Operation | Effect | Purpose |
| --- | --- | --- |
| `data.trim` | pure | Trim leading and trailing Unicode whitespace. |
| `data.split` | pure | Literal text splitting by `separator` (bounded). |
| `data.join` | pure | Join a list of strings with `separator` (capped by `limits.data_bytes`, default 1 MiB). |
| `data.replace` | pure | Literal text replacement (`from` → `to`, capped by `limits.data_bytes`, default 1 MiB). |
| `data.contains` | pure | Substring check (on strings) or element containment check (on arrays). |
| `data.starts_with` | pure | Literal string prefix check. |
| `data.ends_with` | pure | Literal string suffix check. |
| `data.case` | pure | Unicode lowercase or uppercase conversion. |
| `data.lines` | pure | Split text into bounded lines, optionally numbered. |
| `data.decode_result` | pure | Decode a bounded tagged base64 JSON result line (default prefix `SUMMONR-RESULT `) from worker output. |
| `data.inspect_patch` | pure | Validate unified diff paths and file modes across `diff --git`, `---`/`+++`, rename (`rename from`/`rename to`, `rename old`/`rename new`), and copy (`copy from`/`copy to`) headers, returning every touched source and destination path in `files` for scope checks and refusing absolute paths, `..`, `.git`, and any mode that isn't a regular file (symlinks and submodules however the mode is written, such as `0120000`, plus unparseable modes). |
| `data.path_parts` | pure | Split `path` on `/` into `{parent, leaf, segments}`, dropping empty segments (`/srv/data/x` → parent `/srv/data`, leaf `x`). Text only: no filesystem, no `..` normalisation; a path with no segments is an error. |
| `data.paths_outside` | pure | Return sorted paths not matching or nested beneath any owned path boundary. |
| `data.flag_diff_claims` | pure | Flag added diff lines containing unverifiable test, CI, or approval claims (normalizing zero-width and homoglyph obfuscation). |
| `data.scan_diff` | pure | Scan a unified diff's added lines with the `bug-scan` or `bug-scan-tuned` rules (`ruleset`, optional `min_severity` and `exclude_test_files`). Returns `{verdict, reasons, findings, files, files_total, added_lines, scanned_lines}`; `verdict` is `flag`, `clear` or `unknown`, and findings never echo the added text. See [Code-change checkers](../cli-mcp/cli.md#code-change-checkers). |

Next: [Schemas](schemas.md) · [Ritual format](ritual-format.md).
